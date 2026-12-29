use crate::models::domain::audio_input::{is_wordless, typed_text, unworded_note};
use crate::models::domain::message::{AudioAttachment, ChatMessage, Role, ToolCallRecord};
use crate::models::ports::agent::Agent;
use crate::models::ports::interrupt::InterruptWatch;
use crate::models::ports::provider::LlmProvider;
use crate::models::ports::speech_energy::{MicHold, SpeechEnergy};
use crate::models::ports::voice_input::{
    HeardAudio, ModelHears, SpeculativeSignal, VoiceInput, UNWORDED_SPEECH,
};
use crate::models::ports::voice_output::VoiceOutput;
use crate::models::ports::wake_word::{StreamingWakeWordDetector, WakeWordActivation};
use crate::models::services::instant_activation::InstantActivation;
use crate::prompts::SYSTEM_PROMPT;
use crate::security::domain::event::{Event, EventCategory, PrivacySensitivity};
use crate::security::ports::event_log::EventLog;
use crate::shared::domain::agent::{
    AgentRequest, AgentStreamEvent, InterruptReason, VoiceSpeaker, WorkflowEvent, WorkflowState,
};
use crate::shared::services::print_output::PrintOutput;
use crate::shared::services::stdin_input::StdinInput;
use crate::shared::services::voice_control::{StopReason, VoiceControl};
use crate::user_data::domain::answer_feedback::ToolOutcome;
use crate::user_data::domain::message_note::{MessageNote, Receipt};
use crate::user_data::domain::session::{ChatSend, SessionMessage, SessionSurface};
use crate::user_data::ports::session_storage::SessionStorage;
use anyhow::Result;
use futures::StreamExt as _;
use std::io::{self, Write};
use std::sync::Arc;
use uuid::Uuid;

// ── Voice helpers ─────────────────────────────────────────────────────────────

/// Always "chat": the LLM routes tools natively via MCP, so nothing is pre-classified.
fn resolve_voice_role(_message: &str) -> String {
    "chat".to_string()
}

/// Strips the MCP `<server>__` prefix, matching the bare name the egress tracker records.
fn bare_tool_name(tool: &str) -> String {
    match tool.split_once("__") {
        Some((_, bare)) if !bare.is_empty() => bare.to_string(),
        _ => tool.to_string(),
    }
}

/// The row history stores for a tool result that carries `keep`: its stub as `content`, marked
/// `transient`, so neither the result's text nor its card is ever written. `None` keeps `row`.
fn kept_tool_row(row: &serde_json::Value) -> Option<String> {
    let keep = row.get("keep")?.as_str()?.trim();
    if keep.is_empty() {
        return None;
    }
    let mut kept = row.as_object()?.clone();
    kept.remove("keep");
    kept.insert("content".to_string(), serde_json::Value::from(keep));
    kept.insert("transient".to_string(), serde_json::Value::Bool(true));
    Some(serde_json::Value::Object(kept).to_string())
}

/// Control phrases live in `pond-voice` so the desktop shell (separate workspace) shares them.
use pond_voice::control::{classify as classify_voice_command, VoiceCommand};

use crate::user_data::domain::profile::ProfileScope;
use pond_voice::control::is_control_phrase as is_dismissal_or_exit_phrase;

/// The NDJSON contract's cap on tool-result `content`, in chars, not bytes.
const TOOL_RESULT_MAX_CHARS: usize = 2000;

/// Consecutive mic failures before voice mode gives up; ~1 minute at the linear backoff.
const MIC_RETRY_BUDGET: u32 = 10;
/// Base backoff between microphone retries; multiplied by the attempt number.
const MIC_RETRY_BACKOFF_MS: u64 = 1_000;

/// Truncates to `TOOL_RESULT_MAX_CHARS` on a char boundary, so the JSON stays valid.
fn truncate_tool_result(mut content: String) -> String {
    if let Some((byte_idx, _)) = content.char_indices().nth(TOOL_RESULT_MAX_CHARS) {
        content.truncate(byte_idx);
    }
    content
}

// ── Speaking first ───────────────────────────────────────────────────────────

/// Local time of day as minutes past midnight, `[0, 1440)`; `new` is the only constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalTimeOfDay(u16);

impl LocalTimeOfDay {
    /// `None` for an hour outside `0..=23` or a minute outside `0..=59`.
    pub fn new(hour: u32, minute: u32) -> Option<Self> {
        if hour > 23 || minute > 59 {
            return None;
        }
        Some(Self((hour * 60 + minute) as u16))
    }

    /// Minutes past local midnight.
    pub fn minutes(self) -> u16 {
        self.0
    }

    /// The time of day at `at` in the IANA zone `zone`, or in this machine's zone when `zone`
    /// names none.
    pub fn in_zone(zone: &str, at: chrono::DateTime<chrono::Utc>) -> Self {
        use chrono::Timelike;
        let (hour, minute) = match zone.trim().parse::<chrono_tz::Tz>() {
            Ok(tz) => {
                let local = at.with_timezone(&tz);
                (local.hour(), local.minute())
            }
            Err(_) => {
                let local = at.with_timezone(&chrono::Local);
                (local.hour(), local.minute())
            }
        };
        Self((hour * 60 + minute) as u16)
    }
}

/// Why the pond stayed quiet; every variant is a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechRefusal {
    /// The settings read failed, so nothing is known about consent. Silence.
    SettingsUnreadable,
    /// `unprompted_speech_enabled` is off. The default, and the common case.
    NotEnabled,
    /// Inside the quiet-hours window, which is absolute.
    QuietHours,
    /// Unparseable quiet-hours bounds, read as always quiet: a broken row, not a choice.
    QuietHoursUnreadable,
    /// This notification's category is not one the household enabled.
    CategoryNotEnabled,
    /// A turn is in flight; never speak mid-conversation.
    MidConversation,
    /// The utterance is addressed to `Guest`.
    GuestSession,
    /// Addressed to `Household`, i.e. the room: the broadcast this gate exists to prevent.
    NotAddressedToAMember,
    /// The member it is for is not present; anyone who hears it is the wrong person.
    MemberNotPresent,
    /// The member it is for has not asked to hear this kind of thing aloud.
    NotOptedIn,
    /// Inside the member's own quiet hours.
    MemberQuietHours,
    NothingToSay,
}

impl SpeechRefusal {
    /// Short, stable label for structured logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SettingsUnreadable => "settings_unreadable",
            Self::NotEnabled => "not_enabled",
            Self::QuietHours => "quiet_hours",
            Self::QuietHoursUnreadable => "quiet_hours_unreadable",
            Self::CategoryNotEnabled => "category_not_enabled",
            Self::MidConversation => "mid_conversation",
            Self::GuestSession => "guest_session",
            Self::NotAddressedToAMember => "not_addressed_to_a_member",
            Self::MemberNotPresent => "member_not_present",
            Self::NotOptedIn => "not_opted_in",
            Self::MemberQuietHours => "member_quiet_hours",
            Self::NothingToSay => "nothing_to_say",
        }
    }
}

/// What the pond did when it considered speaking first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnpromptedSpeech {
    Spoken,
    Refused(SpeechRefusal),
}

/// Something the pond might say unasked; no field is optional, so the gate defaults nothing.
pub struct UnpromptedUtterance<'a> {
    /// Who this is for. Only [`ProfileScope::Owner`] can be spoken to.
    pub audience: &'a ProfileScope,
    /// `Notification.category` -- `alert` / `info` / `action_required`.
    pub category: &'a str,
    /// What would be said.
    pub text: &'a str,
    /// Members believed present, per presence events; empty is an empty room, so a refusal.
    pub present_members: &'a [String],
    /// The local wall clock, from the same clock the rules engine evaluates its windows against.
    pub now: LocalTimeOfDay,
    /// Whether a turn is currently being served.
    pub turn_in_flight: bool,
}

/// Whether `now` is inside the `[start, end)` quiet window, which may wrap midnight.
/// `None` if a bound isn't `HH:MM`. Equal bounds (compared parsed: `9:00` = `09:00`) are all day.
pub(crate) fn quiet_hours_cover(start: &str, end: &str, now: LocalTimeOfDay) -> Option<bool> {
    let parse = |s: &str| {
        let t = chrono::NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()?;
        LocalTimeOfDay::new(chrono::Timelike::hour(&t), chrono::Timelike::minute(&t))
    };
    let (start, end) = (parse(start)?, parse(end)?);
    Some(if start == end {
        true
    } else if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    })
}

/// Whether the household's quiet hours cover `at`, read in its own time zone. `None` when a
/// bound is unreadable: speech treats that as quiet, a held notice as not.
pub fn household_quiet_at(
    settings: &crate::user_data::domain::settings::Settings,
    at: chrono::DateTime<chrono::Utc>,
) -> Option<bool> {
    quiet_hours_cover(
        &settings.quiet_hours_start,
        &settings.quiet_hours_end,
        LocalTimeOfDay::in_zone(&settings.timezone, at),
    )
}

/// Whether `category` is in the comma-separated `enabled` list; any bad entry means less speech.
fn category_is_speakable(enabled: &str, category: &str) -> bool {
    let wanted = category.trim().to_ascii_lowercase();
    if wanted.is_empty() {
        return false;
    }
    enabled
        .split(',')
        .map(|c| c.trim().to_ascii_lowercase())
        .any(|c| !c.is_empty() && c == wanted)
}

/// Decide whether the pond may say this, unasked; quiet hours are checked before all else.
/// `None` settings (a failed read) refuse rather than fall back to a default that may change.
pub fn decide_unprompted_speech(
    settings: Option<&crate::user_data::domain::settings::Settings>,
    utterance: &UnpromptedUtterance<'_>,
) -> UnpromptedSpeech {
    use UnpromptedSpeech::Refused;

    let Some(settings) = settings else {
        return Refused(SpeechRefusal::SettingsUnreadable);
    };

    // 1. Quiet hours, first and unconditionally.
    let start = settings.quiet_hours_start.trim();
    let end = settings.quiet_hours_end.trim();
    match quiet_hours_cover(start, end, utterance.now) {
        None => return Refused(SpeechRefusal::QuietHoursUnreadable),
        // Equal bounds: quiet all day (disabling speech is `unprompted_speech_enabled`'s job).
        Some(_) if start == end => return Refused(SpeechRefusal::QuietHours),
        Some(true) => return Refused(SpeechRefusal::QuietHours),
        Some(false) => {}
    }

    // 2. Consent.
    if !settings.unprompted_speech_enabled {
        return Refused(SpeechRefusal::NotEnabled);
    }

    // 3. Not while somebody is talking to it.
    if utterance.turn_in_flight {
        return Refused(SpeechRefusal::MidConversation);
    }

    // 4. Category.
    if !category_is_speakable(&settings.unprompted_speech_categories, utterance.category) {
        return Refused(SpeechRefusal::CategoryNotEnabled);
    }

    // 5. Addressed to a member, and only a member.
    let member = match utterance.audience {
        ProfileScope::Owner(id) => id,
        ProfileScope::Guest => return Refused(SpeechRefusal::GuestSession),
        ProfileScope::Household => return Refused(SpeechRefusal::NotAddressedToAMember),
    };

    // 6. Present, i.e. spoke recently: evidence the member is here, not a claim about the room.
    if !utterance.present_members.iter().any(|p| p == member) {
        return Refused(SpeechRefusal::MemberNotPresent);
    }

    if utterance.text.trim().is_empty() {
        return Refused(SpeechRefusal::NothingToSay);
    }

    UnpromptedSpeech::Spoken
}

/// Guard for the working tone: stopping on drop means no early return leaves it playing.
struct WorkingTone {
    output: Arc<dyn VoiceOutput>,
    stopped: bool,
}

impl WorkingTone {
    /// Always returns a guard, even when disabled: stopping a tone that never started is a no-op.
    fn start(output: Arc<dyn VoiceOutput>, enabled: bool) -> Self {
        if enabled {
            output.start_thinking_tone();
        }
        Self {
            output,
            stopped: false,
        }
    }

    /// Stop the tone; idempotent, since the first speakable sentence has several paths.
    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.output.stop_thinking_tone();
        }
    }
}

/// Ends the turn when dropped, so every way out of `stream_response_inner`, an error included, ends
/// what `begin_utterance` began: other audio paused for the turn must not stay paused after it.
struct TurnEnds(Arc<dyn VoiceOutput>);

impl Drop for TurnEnds {
    fn drop(&mut self) {
        self.0.end_utterance();
    }
}

impl Drop for WorkingTone {
    fn drop(&mut self) {
        self.stop();
    }
}

// TTS text handling is in `pond-voice` so the desktop shell (separate workspace) shares it.
use pond_voice::text::{ReplySplitter, SpeechUnit};

use crate::models::services::voice::speech_pipeline::SpeechPipeline;

/// Re-exported to keep pond-core's public API path.
pub use pond_voice::text::filter_thinking;

/// No-LLM fallback title for `ensure_session_title`; empty means no usable words.
fn derive_title_from_text(text: &str) -> String {
    const MAX_WORDS: usize = 6;
    const MAX_CHARS: usize = 60;

    let cleaned = typed_text(text).trim_matches('"').trim_matches('\'');
    let title = cleaned
        .split_whitespace()
        .take(MAX_WORDS)
        .collect::<Vec<_>>()
        .join(" ");
    let title = title.trim().trim_matches('"').trim_matches('\'').trim();

    if title.chars().count() <= MAX_CHARS {
        title.to_string()
    } else {
        let truncated: String = title.chars().take(MAX_CHARS).collect();
        format!("{}…", truncated.trim_end())
    }
}

/// Runs the Wait → Listen → Thinking → Speak loop and owns turn persistence.
/// `provider` is only for titles. Keep `Clone` cheap: the speculative path clones the service.
#[derive(Clone)]
pub struct ChatService {
    agent: Arc<dyn Agent>,
    provider: Option<Arc<dyn LlmProvider>>,
    voice_input: Arc<dyn VoiceInput>,
    voice_output: Arc<dyn VoiceOutput>,
    speech_energy: Arc<dyn SpeechEnergy>,
    /// Defaults to `InstantActivation` (keyboard/stdin mode).
    wake_word_detector: Arc<dyn StreamingWakeWordDetector>,
    /// Moves only when a different voice wakes the loop (`with_voice_identity`).
    session_id: Arc<std::sync::RwLock<String>>,
    session_storage: Arc<dyn SessionStorage>,
    /// Sent on every completion; defaults to `SYSTEM_PROMPT`.
    system_prompt: String,
    /// Optional Answer Reviewer — adversarial post-inference quality gate.
    answer_reviewer: Option<Arc<dyn crate::models::ports::answer_reviewer::AnswerReviewer>>,
    /// When set, `persist_assistant_turn` records Agent, Inference and per-tool events.
    event_log: Option<Arc<dyn EventLog>>,
    /// `emit_event` also forwards here, e.g. to the `--json-events` NDJSON writer.
    event_sink: Option<WorkflowEventSink>,
    /// Human banners on stdout; `false` in `--json-events` mode, where stdout is NDJSON only.
    stdout_diagnostics: bool,
    /// When set, confirmed voice turns record a `TurnMetrics` row, as the REST path does.
    telemetry: Option<Arc<dyn crate::security::ports::telemetry::TelemetryPort>>,
    /// Model identifier for telemetry rows (the CLI knows `--model`).
    model_name: Option<String>,
    /// Whose turns these are. See [`with_profile_scope`](Self::with_profile_scope).
    profile_scope: ProfileScope,
    /// See [`with_device_locked`](Self::with_device_locked).
    device_locked: bool,
    /// See [`with_visitor`](Self::with_visitor).
    from_visitor: bool,
    /// Mirrors `settings.voice_thinking_tone_enabled`; defaults true, like that setting.
    thinking_tone: bool,
    /// Whether reasoning text may be stored at all; off unless `with_thinking` turns it on.
    persist_thinking: bool,
    /// This turn's reasoning, drained by `persist_assistant_turn`, which mints the id to key it.
    thinking_blocks: Arc<std::sync::Mutex<Vec<String>>>,
    /// The desktop shell's stop and interrupt commands; `None` outside `--json-events`.
    control: Option<VoiceControl>,
    /// The last state announced was Speak, which a reused speculative reply may already be in.
    speaking: Arc<std::sync::atomic::AtomicBool>,
    /// Raced by each turn in place of the energy barge-in; also turns on `wake`/`interrupt` events.
    interrupt_watch: Option<Arc<dyn InterruptWatch>>,
    /// Told every state the loop announces, so a front end can follow the loop.
    state_observer: Option<StateObserver>,
    /// Told the text of everything the loop says, as it goes to synthesis.
    spoken_observer: Option<SpokenObserver>,
    /// The session row is made at the first turn, so a loop nobody talks to leaves none.
    session_on_first_turn: bool,
    session_made: Arc<std::sync::atomic::AtomicBool>,
    /// Where a session this service makes was started.
    surface: Option<SessionSurface>,
    /// What this turn's tools set or failed to set, kept with the reply when it is stored.
    turn_receipts: Arc<std::sync::Mutex<Vec<Receipt>>>,
    /// Whether each tool call of this turn worked, drained by `persist_assistant_turn`.
    turn_tool_outcomes: Arc<std::sync::Mutex<Vec<ToolOutcome>>>,
    /// Voice Match names the speaker: their context, and their own session.
    voice_identity: Option<SpeakerContext>,
    /// Who woke the loop for the turn under way; `None` when nobody was recognised.
    waker: Arc<std::sync::Mutex<Option<VoiceSpeaker>>>,
    /// An unrecognised speaker's scope, in place of `profile_scope`, when the loop knows how.
    unrecognised_scope: Option<UnrecognisedScope>,
    /// When the model hears, a voice turn carries its recording beside the transcript.
    model_hearing: Option<Arc<dyn ModelHears>>,
}

/// A member's context for a turn they spoke, as the routes build it for a typed one.
pub type SpeakerContext = Arc<
    dyn Fn(String) -> futures::future::BoxFuture<'static, Option<crate::prompts::ProfileContext>>
        + Send
        + Sync,
>;

/// The scope of a turn no voice was recognised for, asked each turn, since members come and go
/// while a room runs.
pub type UnrecognisedScope =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, ProfileScope> + Send + Sync>;

/// A shared microphone's rule for a voice it does not recognise:
/// [`scope_without_evidence`](crate::user_data::services::identity_resolution::scope_without_evidence),
/// asked each turn.
pub fn unrecognised_voice_scope(
    profiles: Option<Arc<dyn crate::user_data::ports::profile::ProfileRepository + Send + Sync>>,
) -> UnrecognisedScope {
    Arc::new(move || {
        let profiles = profiles.clone();
        Box::pin(async move {
            crate::user_data::services::identity_resolution::scope_without_evidence(
                profiles.as_deref(),
            )
            .await
        })
    })
}

/// Hears each `WorkflowState` the loop enters, synchronously, from `emit_event`.
pub type StateObserver = Arc<dyn Fn(WorkflowState) + Send + Sync>;

/// Hears the text of each unit of speech as it goes to synthesis, e.g. so the ear can tell the
/// pond's own words, heard back through the room, from a person's.
pub type SpokenObserver = Arc<dyn Fn(&str) + Send + Sync>;

/// Result of one non-persisting agent stream, with the stats from its `Done` event.
#[derive(Debug)]
struct TurnOutcome {
    text: String,
    usage: Option<crate::models::ports::provider::UsageStats>,
    stats: Option<crate::shared::domain::turn_stats::TurnStats>,
    total_latency_ms: u64,
    /// The model called a tool, so it made something of what it was asked.
    used_tool: bool,
    /// Whether each tool call worked. Kept only with a reply that was heard out: these go with a
    /// reply that is cut or thrown away.
    tool_outcomes: Vec<ToolOutcome>,
    /// Set when the user spoke over the reply, which ended it unfinished.
    barged_in: Option<BargedIn>,
}

/// A wordless follow-up with less speech than this may be noise, or too little to understand.
const CLEAR_SPEECH_MS: u32 = 600;
/// Wordless follow-ups in a row, with no tool called, after which the wake word is needed again:
/// one when it may be noise, and more when it is long enough to be a person. A television is as
/// long, so there is an end to those too.
const DOUBTFUL_FOLLOW_UPS: u32 = 1;
const WORDLESS_FOLLOW_UPS: u32 = 3;

/// The user talked over the reply.
#[derive(Debug)]
struct BargedIn {
    /// When they started, pre-roll included; the follow-up capture begins here.
    onset: std::time::Instant,
    /// Keeps the mic open until the follow-up capture claims it, so nothing said is lost between.
    hold: MicHold,
    /// Set by an interrupt watch; the energy barge-in leaves it `None` and emits no event.
    why: Option<InterruptReason>,
}

struct BargeInWatch {
    handle: tokio::task::JoinHandle<()>,
    /// Here rather than in the task, so a reply heard out lets go of the mic as it ends; the
    /// task takes it only to hand it on with a barge-in.
    hold: Arc<std::sync::Mutex<Option<MicHold>>>,
}

impl Drop for BargeInWatch {
    fn drop(&mut self) {
        self.handle.abort();
        let hold = self.hold.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(hold);
    }
}

/// A reply being thought or spoken in its own task.
struct RunningReply {
    handle: tokio::task::JoinHandle<Result<TurnOutcome>>,
    /// Ends the reply where it is, so what it had said comes back; dropping it does nothing.
    end: tokio::sync::oneshot::Sender<()>,
}

/// How long an ended reply has to hand back what it had said before it is cancelled. Only one
/// still waiting for its model, which has said nothing, needs longer.
const REPLY_ENDS_WITHIN: std::time::Duration = std::time::Duration::from_millis(500);

/// How long a request's early save may hold its reply up; the turn's end saves it otherwise.
const REQUEST_SAVED_WITHIN: std::time::Duration = std::time::Duration::from_millis(250);

type SpeculativeReply = (String, RunningReply);

/// A confirmed request, saved before its reply so nothing that ends the reply early loses it.
struct KeptRequest {
    /// Fixed once, so trying again cannot store the request twice.
    id: String,
    text: String,
    /// What was recorded, when `text` has no words for it.
    recording: Option<AudioAttachment>,
    saved: bool,
}

/// Aborts and silences a speculative reply nobody took, e.g. when a stop drops the listen.
struct SpeculativeJob {
    job: Option<SpeculativeReply>,
    voice_output: Arc<dyn VoiceOutput>,
}

impl Drop for SpeculativeJob {
    fn drop(&mut self) {
        if let Some((_, reply)) = self.job.take() {
            reply.handle.abort();
            self.voice_output.stop_speaking();
            self.voice_output.stop_thinking_tone();
        }
    }
}

/// Workflow-event observer, e.g. the `--json-events` NDJSON writer the desktop shell parses.
pub type WorkflowEventSink = Arc<dyn Fn(&WorkflowEvent) + Send + Sync>;

impl ChatService {
    pub fn new(
        agent: Arc<dyn Agent>,
        session_id: String,
        session_storage: Arc<dyn SessionStorage>,
    ) -> Self {
        Self {
            agent,
            provider: None,
            voice_input: Arc::new(StdinInput::new()),
            voice_output: Arc::new(PrintOutput),
            speech_energy: Arc::new(crate::models::ports::speech_energy::NoEnergy),
            wake_word_detector: Arc::new(InstantActivation),
            session_id: Arc::new(std::sync::RwLock::new(session_id)),
            session_storage,
            system_prompt: SYSTEM_PROMPT.to_string(),
            answer_reviewer: None,
            event_log: None,
            event_sink: None,
            stdout_diagnostics: true,
            telemetry: None,
            model_name: None,
            profile_scope: ProfileScope::Household,
            device_locked: false,
            from_visitor: false,
            thinking_tone: true,
            persist_thinking: true,
            thinking_blocks: Arc::new(std::sync::Mutex::new(Vec::new())),
            control: None,
            speaking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interrupt_watch: None,
            state_observer: None,
            spoken_observer: None,
            session_on_first_turn: false,
            session_made: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            surface: None,
            turn_receipts: Arc::new(std::sync::Mutex::new(Vec::new())),
            turn_tool_outcomes: Arc::new(std::sync::Mutex::new(Vec::new())),
            voice_identity: None,
            waker: Arc::new(std::sync::Mutex::new(None)),
            unrecognised_scope: None,
            model_hearing: None,
        }
    }

    /// Play (or suppress) the working tone; pass the household's setting, not a literal.
    pub fn with_thinking_tone(mut self, enabled: bool) -> Self {
        self.thinking_tone = enabled;
        self
    }

    /// Allow this turn's reasoning text to be persisted; pass the user's setting, not a literal.
    pub fn with_thinking(mut self, enabled: bool) -> Self {
        self.persist_thinking = enabled;
        self
    }

    /// Offer one reasoning passage; the privacy gate is here, so handlers call it unconditionally.
    /// `&self` because SSE handlers hold the service across awaits inside `async_stream!`.
    pub fn record_thinking(&self, block: impl Into<String>) {
        if !self.persist_thinking {
            return;
        }
        let block = block.into();
        if block.trim().is_empty() {
            return;
        }
        if let Ok(mut buf) = self.thinking_blocks.lock() {
            buf.push(block);
        }
    }

    /// Attach the activity log; recording is best-effort and never fatal.
    pub fn with_event_log(mut self, event_log: Arc<dyn EventLog>) -> Self {
        self.event_log = Some(event_log);
        self
    }

    /// Attach a telemetry sink so confirmed voice turns record `TurnMetrics`.
    pub fn with_telemetry(
        mut self,
        telemetry: Arc<dyn crate::security::ports::telemetry::TelemetryPort>,
    ) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// Set the model identifier used in telemetry rows.
    pub fn with_model_name(mut self, model_name: impl Into<String>) -> Self {
        self.model_name = Some(model_name.into());
        self
    }

    /// Scope this session's turns are written under; must match `AgentRequest.profile_scope`.
    pub fn with_profile_scope(mut self, scope: ProfileScope) -> Self {
        self.profile_scope = scope;
        self
    }

    /// The asking phone is locked, so [`chat_once`](Self::chat_once) tells the model why the
    /// turn has no personal tools; the caller narrows the scope itself.
    pub fn with_device_locked(mut self, locked: bool) -> Self {
        self.device_locked = locked;
        self
    }

    /// The turn [`chat_once`](Self::chat_once) sends came from a visitor's device
    /// (`AgentRequest::from_visitor`).
    pub fn with_visitor(mut self, from_visitor: bool) -> Self {
        self.from_visitor = from_visitor;
        self
    }

    /// Speak unasked, or (usually) decline; the only unprompted speech path, so add any here.
    /// A playback failure is logged but still reports `Spoken`: it is not a gate refusal.
    pub async fn speak_unprompted(
        &self,
        settings: Option<&crate::user_data::domain::settings::Settings>,
        utterance: &UnpromptedUtterance<'_>,
    ) -> UnpromptedSpeech {
        let decision = decide_unprompted_speech(settings, utterance);
        match &decision {
            UnpromptedSpeech::Refused(reason) => {
                tracing::debug!(
                    reason = reason.as_str(),
                    category = %utterance.category,
                    "declined to speak unprompted"
                );
            }
            UnpromptedSpeech::Spoken => {
                self.report_spoken(utterance.text);
                if let Err(e) = self.voice_output.speak(utterance.text).await {
                    tracing::warn!(error = %e, "unprompted speech failed to play");
                }
            }
        }
        decision
    }

    /// Attach an Answer Reviewer for post-inference adversarial quality review.
    pub fn with_answer_reviewer(
        mut self,
        reviewer: Arc<dyn crate::models::ports::answer_reviewer::AnswerReviewer>,
    ) -> Self {
        self.answer_reviewer = Some(reviewer);
        self
    }

    /// Access the LLM provider (if set) for constructing tool agents etc.
    pub fn provider_ref(&self) -> &Option<Arc<dyn LlmProvider>> {
        &self.provider
    }

    /// Attach an LLM provider, used only for session title generation.
    pub fn with_provider(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Override the input source.  Defaults to `StdinInput`.
    pub fn with_voice_input(mut self, input: Arc<dyn VoiceInput>) -> Self {
        self.voice_input = input;
        self
    }

    /// Override the voice output.  Defaults to `PrintOutput` (stdout).
    pub fn with_voice_output(mut self, output: Arc<dyn VoiceOutput>) -> Self {
        self.voice_output = output;
        self
    }

    pub fn with_speech_energy(mut self, energy: Arc<dyn SpeechEnergy>) -> Self {
        self.speech_energy = energy;
        self
    }

    /// Listen for the user talking over the reply, holding the mic open until then.
    fn watch_for_barge_in(
        &self,
        barged: tokio::sync::oneshot::Sender<BargedIn>,
    ) -> Option<BargeInWatch> {
        use pond_voice::barge;

        if self.speech_energy.is_inert() {
            return None;
        }

        let energy = self.speech_energy.clone();
        let voice_output = self.voice_output.clone();
        let hold = Arc::new(std::sync::Mutex::new(Some(energy.hold_mic())));
        let task_hold = hold.clone();

        let handle = tokio::spawn(async move {
            let mut gate = barge::BargeIn::while_speaking();
            let poll = std::time::Duration::from_millis(barge::POLL_MS);
            let pre_roll = std::time::Duration::from_millis(barge::ONSET_PRE_ROLL_MS);
            let mut warned_inert = false;

            loop {
                tokio::time::sleep(poll).await;

                if voice_output.is_playing() == Some(false) {
                    // Between sentences (a tool running): loud talk then is not over the reply.
                    gate.reset();
                    continue;
                }
                let Some(rms) = energy.recent_rms(barge::WINDOW_MS) else {
                    gate.reset();
                    if !warned_inert {
                        tracing::debug!("barge-in inert: the microphone is not open for this turn");
                        warned_inert = true;
                    }
                    continue;
                };

                if let Some(began) = gate.on_window(rms, std::time::Instant::now()) {
                    tracing::debug!(rms, "barge-in: the user spoke over the reply");
                    let onset = began.checked_sub(pre_roll).unwrap_or(began);
                    let hold = task_hold
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .unwrap_or_else(MicHold::none);
                    // Before silencing, so the turn ends before it can start another sentence.
                    let _ = barged.send(BargedIn {
                        onset,
                        hold,
                        why: None,
                    });
                    voice_output.stop_speaking();
                    return;
                }
            }
        });

        Some(BargeInWatch { handle, hold })
    }

    /// Race each turn against `watch` instead of the energy barge-in, and announce wakes and
    /// interrupts as NDJSON `wake`/`interrupt` events.
    pub fn with_interrupt_watch(mut self, watch: Arc<dyn InterruptWatch>) -> Self {
        self.interrupt_watch = Some(watch);
        self
    }

    /// Tell `observer` each state the loop announces, e.g. to move the ear through Think and Speak.
    pub fn with_state_observer(mut self, observer: StateObserver) -> Self {
        self.state_observer = Some(observer);
        self
    }

    /// Tell `observer` the text of everything the loop says, as it goes to synthesis.
    pub fn with_spoken_observer(mut self, observer: SpokenObserver) -> Self {
        self.spoken_observer = Some(observer);
        self
    }

    /// The session the loop writes to now.
    pub fn session_id(&self) -> String {
        self.session_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// A recognised voice makes the turn its speaker's: their scope and `context`, the session
    /// marked as theirs (source `Voice`), and a session of its own when another voice held this one.
    pub fn with_voice_identity(mut self, context: SpeakerContext) -> Self {
        self.voice_identity = Some(context);
        self
    }

    /// The wake's speaker becomes the turn's; a session another speaker held is left for a new one.
    async fn note_waker(&self, who: Option<VoiceSpeaker>) {
        if self.voice_identity.is_none() {
            return;
        }
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = who.clone();
        let session = self.session_id();
        let held = match self.session_storage.get_session_identity(&session).await {
            Ok(identity) => identity.profile_id,
            // No row yet: the first turn makes it, for this speaker.
            Err(_) => return,
        };
        let speaker = who.as_ref().map(|w| w.profile_id.as_str());
        let has_turns = self
            .session_storage
            .count_messages(&session)
            .await
            .unwrap_or(0)
            > 0;
        // An unrecognised voice after a member's turns must not write into that member's session.
        let another = match (held.as_deref(), speaker) {
            (Some(held), Some(speaker)) => held != speaker,
            (Some(_), None) => true,
            (None, Some(_)) => has_turns,
            (None, None) => false,
        };
        if !another {
            return;
        }
        let fresh = Uuid::new_v4().to_string();
        tracing::info!(
            from = %session,
            to = %fresh,
            "voice: another voice woke the loop; it gets a session of its own"
        );
        *self.session_id.write().unwrap_or_else(|e| e.into_inner()) = fresh.clone();
        self.session_made
            .store(false, std::sync::atomic::Ordering::Release);
        self.emit_event(WorkflowEvent::Ready { session_id: fresh });
    }

    /// A shared microphone's rule for a voice it does not recognise: asked each turn, in place
    /// of the loop's fixed scope.
    pub fn with_unrecognised_scope(mut self, scope: UnrecognisedScope) -> Self {
        self.unrecognised_scope = Some(scope);
        self
    }

    /// Let the model hear each voice turn's recording whenever `hearing` says it can.
    pub fn with_model_hearing(mut self, hearing: Arc<dyn ModelHears>) -> Self {
        self.model_hearing = Some(hearing);
        self
    }

    /// The turn's recording, for a model that hears it. The model goes by what it hears, so the
    /// transcript rides along only as `heard_as`, for memory recall and tool choice.
    async fn heard_audio_for_turn(
        &self,
        heard: Option<HeardAudio>,
        transcript: &str,
    ) -> Vec<crate::models::domain::message::AudioAttachment> {
        use base64::Engine as _;
        let (Some(HeardAudio { wav, voiced_ms }), Some(hearing)) = (heard, &self.model_hearing)
        else {
            return Vec::new();
        };
        if !hearing.model_hears().await {
            return Vec::new();
        }
        tracing::info!(
            target: "giap::trace",
            kind = "voice_turn_heard",
            seconds = wav.len().saturating_sub(44) as f64 / 32_000.0,
            voiced_ms,
            worded = transcript != UNWORDED_SPEECH,
            "the model hears this voice turn's recording"
        );
        vec![crate::models::domain::message::AudioAttachment {
            data: base64::engine::general_purpose::STANDARD.encode(&wav),
            mime_type: "audio/wav".to_string(),
            name: None,
            // Words the transcriber could not make are no query for memory recall or tool choice.
            heard_as: Some(match transcript {
                UNWORDED_SPEECH => String::new(),
                words => words.to_string(),
            }),
        }]
    }

    async fn unrecognised_turn_scope(&self) -> ProfileScope {
        match &self.unrecognised_scope {
            Some(scope) => scope().await,
            None => self.profile_scope.clone(),
        }
    }

    /// Hands the saved turn to whoever waits for its member's next one; a turn that is no one
    /// member's is nobody's next.
    async fn member_turn_saved(&self) {
        use crate::user_data::services::condition_events;
        use crate::user_data::services::intentions::ConditionEvent;
        let spoke = match &self.voice_identity {
            Some(_) => self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            None => None,
        };
        let member = match spoke {
            Some(who) => Some(who.profile_id),
            None => self
                .unrecognised_turn_scope()
                .await
                .owner_id()
                .map(str::to_string),
        };
        if let Some(profile_id) = member {
            condition_events::raise(ConditionEvent::Chat { profile_id });
        }
    }

    /// The turn's scope and context: the recognised speaker's, else the loop's own.
    async fn turn_speaker(&self) -> (ProfileScope, Option<crate::prompts::ProfileContext>) {
        let Some(context) = &self.voice_identity else {
            return (self.unrecognised_turn_scope().await, None);
        };
        let who = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(who) = who else {
            return (self.unrecognised_turn_scope().await, None);
        };
        self.mark_session_as(&who.profile_id).await;
        let context = context(who.profile_id.clone()).await;
        (ProfileScope::Owner(who.profile_id), context)
    }

    async fn mark_session_as(&self, profile_id: &str) {
        let identity = crate::user_data::domain::session::SessionIdentity {
            profile_id: Some(profile_id.to_string()),
            source: crate::user_data::domain::session::IdentificationSource::Voice,
            confidence: None,
        };
        if let Err(e) = self
            .session_storage
            .set_session_identity_if_stronger(&self.session_id(), &identity)
            .await
        {
            tracing::warn!(error = %e, "voice: could not mark the session as the speaker's");
        }
    }

    /// Make the session row at the first turn instead of expecting it to exist.
    pub fn with_session_on_first_turn(mut self) -> Self {
        self.session_on_first_turn = true;
        self
    }

    /// Hands over what the turn's tools set or failed to set, for the reply about to be stored.
    pub fn note_turn_receipts(&self, receipts: Vec<Receipt>) {
        self.turn_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(receipts);
    }

    /// Hands over whether each of the turn's tool calls worked, for the finished answer
    /// [`Self::persist_assistant_turn`] is about to store. A turn that was cut short hands none.
    pub fn note_tool_outcomes(&self, outcomes: Vec<ToolOutcome>) {
        self.turn_tool_outcomes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(outcomes);
    }

    /// Takes the turn's receipts as the note for its reply; nothing is left for the next turn.
    fn take_turn_note(&self) -> MessageNote {
        MessageNote {
            receipts: std::mem::take(
                &mut *self.turn_receipts.lock().unwrap_or_else(|e| e.into_inner()),
            ),
            ..MessageNote::default()
        }
    }

    /// Names where a session made on the first turn was started.
    pub fn with_surface(mut self, surface: SessionSurface) -> Self {
        self.surface = Some(surface);
        self
    }

    /// Makes the session row the first time a turn needs it, and records where it began; a failure
    /// is left to the next call. A row that is already there may still lack that: a call cut off
    /// while the database was busy leaves its insert to land afterwards.
    async fn ensure_session(&self) {
        use std::sync::atomic::Ordering;
        if !self.session_on_first_turn || self.session_made.load(Ordering::Acquire) {
            return;
        }
        let session_id = self.session_id();
        if self.session_storage.get_session(&session_id).await.is_err() {
            if let Err(e) = self
                .session_storage
                .create_session(session_id.clone())
                .await
            {
                tracing::warn!(
                    %session_id,
                    error = %e,
                    "could not make the voice session at its first turn"
                );
                return;
            }
        }
        if let Some(surface) = self.surface {
            // Never moves a surface already recorded.
            if let Err(e) = self
                .session_storage
                .mark_surface(&session_id, surface, None)
                .await
            {
                tracing::warn!(%session_id, error = %e, "could not record where a session began");
                return;
            }
        }
        self.session_made.store(true, Ordering::Release);
    }

    fn report_spoken(&self, text: &str) {
        if let Some(observer) = &self.spoken_observer {
            observer(text);
        }
    }

    /// Set the wake-word detector; defaults to `InstantActivation` (no wait).
    pub fn with_wake_word_detector(mut self, detector: Arc<dyn StreamingWakeWordDetector>) -> Self {
        self.wake_word_detector = detector;
        self
    }

    /// Let the desktop shell stop the session and interrupt turns (`run_loop` only).
    pub fn with_control(mut self, control: VoiceControl) -> Self {
        self.control = Some(control);
        self
    }

    fn stop_requested(&self) -> Option<StopReason> {
        self.control.as_ref().and_then(VoiceControl::stop_requested)
    }

    /// Never resolves without a control channel.
    async fn stop_signal(&self) -> StopReason {
        match &self.control {
            Some(control) => control.stopped().await,
            None => std::future::pending().await,
        }
    }

    /// The first interrupt after this call; never resolves without a control channel.
    fn interrupt_signal(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let next = self.control.as_ref().map(VoiceControl::next_interrupt);
        async move {
            match next {
                Some(next) => next.await,
                None => std::future::pending().await,
            }
        }
    }

    /// `fut`'s output, or the stop reason if a stop comes first. An earlier stop wins unpolled.
    async fn unless_stopped<T>(
        &self,
        fut: impl std::future::Future<Output = T>,
    ) -> std::result::Result<T, StopReason> {
        tokio::select! {
            biased;
            reason = self.stop_signal() => Err(reason),
            out = fut => Ok(out),
        }
    }

    /// Silence a turn in flight and end it, returning what it had said; `None` when it had to be
    /// cancelled. Either way its stream is dropped, which stops Goose's inference within a token.
    async fn end_turn(&self, reply: RunningReply) -> Option<TurnOutcome> {
        self.voice_output.stop_speaking();
        self.voice_output.stop_thinking_tone();
        let RunningReply { mut handle, end } = reply;
        // A reply that has just finished no longer listens for this, and is read below all the same.
        let _ = end.send(());
        match tokio::time::timeout(REPLY_ENDS_WITHIN, &mut handle).await {
            Ok(Ok(Ok(outcome))) => Some(outcome),
            Ok(Ok(Err(e))) => {
                tracing::warn!(error = %e, "voice: an interrupted reply had already failed");
                None
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "voice: an interrupted reply's task had already ended");
                None
            }
            Err(_) => {
                tracing::debug!("voice: an interrupted reply had not begun, so it was cancelled");
                handle.abort();
                None
            }
        }
    }

    /// Override the system prompt; `prompts::build_system_prompt()` builds one from `Settings`.
    pub fn with_system_prompt(mut self, prompt: String) -> Self {
        self.system_prompt = prompt;
        self
    }

    /// Attach a workflow-event sink; it runs synchronously in the loop, so keep it cheap.
    pub fn with_event_sink(mut self, sink: WorkflowEventSink) -> Self {
        self.event_sink = Some(sink);
        self
    }

    /// Whether `run_loop` prints banners to stdout; `false` for `--json-events` (NDJSON only).
    pub fn with_stdout_diagnostics(mut self, enabled: bool) -> Self {
        self.stdout_diagnostics = enabled;
        self
    }

    /// Single-shot chat; Goose keeps its own history, so `SessionStorage` only feeds the REST API.
    pub async fn chat_once(&self, message: String) -> Result<String> {
        let user_msg = ChatMessage::user(message.clone());
        let session_msg =
            SessionMessage::new(Uuid::new_v4().to_string(), self.session_id(), user_msg);
        self.session_storage
            .add_message(self.session_id(), session_msg)
            .await?;
        self.member_turn_saved().await;

        let request = AgentRequest {
            message: message.clone(),
            session_id: self.session_id(),
            model_role: resolve_voice_role(&message),
            images: Vec::new(),
            audio: Vec::new(),
            voice_mode: false,
            canvas_mode: false,
            // From the builder: this serves both REST /chat and the voice loop.
            profile_scope: self.profile_scope.clone(),
            // Voice has no speaker identification, so no member's preferences apply.
            profile_context: None,
            tool_group_allowlist: None,
            warmup: false,
            suggestion_context: None,
            deep_research_task: None,
            deep_research_clarify: None,
            interview: None,
            device_place: None,
            device_locked: self.device_locked,
            unattended: false,
            from_visitor: self.from_visitor,
            unknown_follow_up: false,
        };
        let response_text = self.agent.chat(request).await?.text;

        let assistant_msg = ChatMessage::assistant(response_text.clone());
        let session_msg =
            SessionMessage::new(Uuid::new_v4().to_string(), self.session_id(), assistant_msg);
        self.session_storage
            .add_message(self.session_id(), session_msg)
            .await?;

        self.maybe_generate_title(&message, &response_text).await;

        Ok(response_text)
    }

    /// Best-effort title after the first exchange, using the idle re-titler's prompt and rules.
    /// Stored as `model` provenance so the idle pass may correct this early guess later.
    async fn maybe_generate_title(&self, user_text: &str, assistant_text: &str) {
        use crate::shared::services::session_title::{normalise_title, TITLE_SYSTEM_PROMPT};
        let provider = match &self.provider {
            Some(p) => p,
            None => return,
        };

        if let Ok(session) = self.session_storage.get_session(&self.session_id()).await {
            if session.title.is_some() {
                return;
            }
        }

        // First exchange only (2 messages; fetch 3 to tell). The newest id is how far the
        // title reaches, which the idle pass needs to tell if the chat outgrew it.
        let through_message_id = match self
            .session_storage
            .get_messages_paginated(&self.session_id(), 3, 0)
            .await
        {
            Ok(msgs) if msgs.len() == 2 => msgs[1].id.clone(),
            _ => return,
        };

        let context = match is_wordless(user_text) {
            true => format!("Assistant: {assistant_text}"),
            false => format!("User: {user_text}\nAssistant: {assistant_text}"),
        };
        let messages = vec![ChatMessage::user(&context)];

        match provider.complete(TITLE_SYSTEM_PROMPT, messages).await {
            Ok(response) => {
                // Shared normaliser, so this path can't emit titles the re-titler would reject.
                let Some(title) = normalise_title(&response.content) else {
                    tracing::debug!(
                        session_id = %self.session_id(),
                        "title generation returned nothing usable — leaving it to the fallback"
                    );
                    return;
                };

                // Not `update_title`: that marks a human rename, which the idle pass won't touch.
                if let Err(e) = self
                    .session_storage
                    .set_generated_title(&self.session_id(), &title, &through_message_id)
                    .await
                {
                    tracing::warn!(
                        session_id = %self.session_id(),
                        error = %e,
                        "Failed to save LLM-generated session title"
                    );
                } else {
                    tracing::info!(
                        session_id = %self.session_id(),
                        title = %title,
                        "Auto-generated session title (LLM)"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    session_id = %self.session_id(),
                    error = %e,
                    "LLM title generation failed (non-fatal)"
                );
            }
        }
    }

    /// Persist the user side of a turn; call before streaming so it survives a stream error.
    pub async fn persist_user_message(&self, message: &str) -> Result<()> {
        self.persist_user_message_with_images(message, Vec::new())
            .await
            .map(|_| ())
    }

    /// Persist the user side of a turn with its images, returning the row id.
    /// The row commits before inference, so the caller needs the id to retract an aborted turn.
    pub async fn persist_user_message_with_images(
        &self,
        message: &str,
        images: Vec<crate::models::domain::message::ImageAttachment>,
    ) -> Result<String> {
        let row = self.user_row(message, images);
        let id = row.id.clone();
        self.session_storage
            .add_message(self.session_id(), row)
            .await?;
        self.member_turn_saved().await;
        Ok(id)
    }

    /// [`Self::persist_user_message_with_images`] for a message sent under the phone's own id,
    /// recorded in the same write. `None`, with nothing saved, when that id already has a record.
    pub async fn persist_user_message_once(
        &self,
        message: &str,
        images: Vec<crate::models::domain::message::ImageAttachment>,
        send: ChatSend,
    ) -> Result<Option<String>> {
        let row = self.user_row(message, images);
        let id = row.id.clone();
        let send = ChatSend {
            message_id: Some(id.clone()),
            ..send
        };
        if !self
            .session_storage
            .add_message_once(self.session_id(), row, &send)
            .await?
        {
            return Ok(None);
        }
        self.member_turn_saved().await;
        Ok(Some(id))
    }

    fn user_row(
        &self,
        message: &str,
        images: Vec<crate::models::domain::message::ImageAttachment>,
    ) -> SessionMessage {
        SessionMessage::new(
            Uuid::new_v4().to_string(),
            self.session_id(),
            ChatMessage::user_with_images(message, images),
        )
    }

    /// Persist the assistant side of a turn, after the agent stream drains. Returns the answer's id.
    /// `tool_results` is one JSON string per call, in order; `usage` is `(prompt, completion)`.
    /// A row carrying `keep` is stored as that stub, never its content (`kept_tool_row`).
    pub async fn persist_assistant_turn(
        &self,
        tool_results: Vec<String>,
        assistant_text: &str,
        usage: Option<(u32, u32)>,
        model_name: Option<&str>,
    ) -> Result<String> {
        // Taken even when nothing is saved, or the next answer would claim them.
        let outcomes = std::mem::take(
            &mut *self
                .turn_tool_outcomes
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        // Entries carry `tool`, `tool_call_id`, `arguments`; an unparseable one still persists.
        let parsed: Vec<Option<serde_json::Value>> = tool_results
            .iter()
            .map(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .collect();

        let field = |v: &Option<serde_json::Value>, key: &str| -> Option<String> {
            v.as_ref()
                .and_then(|v| v.get(key))
                .and_then(|t| t.as_str())
                .map(str::to_string)
        };

        let tool_names: Vec<String> = parsed
            .iter()
            .filter_map(|v| field(v, "tool").map(|t| bare_tool_name(&t)))
            .collect();

        // The calls this turn made, linked to the tool rows below by id.
        let tool_calls: Vec<ToolCallRecord> = parsed
            .iter()
            .filter_map(|v| {
                Some(ToolCallRecord {
                    id: field(v, "tool_call_id")?,
                    name: field(v, "tool")?,
                    arguments: field(v, "arguments").unwrap_or_else(|| "{}".to_string()),
                })
            })
            .collect();

        for (content, v) in tool_results.into_iter().zip(parsed.iter()) {
            let content = match v {
                Some(row) => kept_tool_row(row).unwrap_or(content),
                None => content,
            };
            let sm = SessionMessage::new(
                Uuid::new_v4().to_string(),
                self.session_id(),
                ChatMessage::tool_result(content, field(v, "tool_call_id").unwrap_or_default()),
            );
            self.session_storage
                .add_message(self.session_id(), sm)
                .await?;
        }
        let assistant_id = Uuid::new_v4().to_string();
        let sm = SessionMessage::new(
            assistant_id.clone(),
            self.session_id(),
            ChatMessage::assistant_with_tool_calls(assistant_text, tool_calls),
        )
        .with_token_counts(usage.map(|(p, _)| p), usage.map(|(_, c)| c))
        .with_note(self.take_turn_note());
        self.session_storage
            .add_message(self.session_id(), sm)
            .await?;

        // After the assistant row commits: `session_thinking` has a foreign key onto it.
        // Best-effort; a failure here must not cost the committed turn.
        self.persist_thinking_blocks(&assistant_id).await;
        self.persist_tool_outcomes(&assistant_id, &outcomes).await;

        if let Some((prompt, completion)) = usage {
            if prompt > 0 || completion > 0 {
                let _ = self
                    .session_storage
                    .increment_usage(&self.session_id(), prompt, completion, model_name)
                    .await;
            }
        }

        // Handlers attach no provider, so this no-LLM fallback is what titles most sessions.
        self.ensure_session_title().await;

        self.record_turn_activity(&tool_names, usage, model_name)
            .await;

        Ok(assistant_id)
    }

    /// Drain the turn's reasoning into storage, keyed to its assistant row.
    /// Always drains, even on failure: a long-lived service must not carry it into the next turn.
    async fn persist_thinking_blocks(&self, assistant_message_id: &str) {
        let blocks: Vec<String> = match self.thinking_blocks.lock() {
            Ok(mut buf) => std::mem::take(&mut *buf),
            Err(poisoned) => {
                // Still clear a poisoned buffer: stale text leaking into the next turn is worse.
                let mut buf = poisoned.into_inner();
                std::mem::take(&mut *buf)
            }
        };
        if blocks.is_empty() || !self.persist_thinking {
            return;
        }
        if let Err(e) = self
            .session_storage
            .add_thinking(&self.session_id(), assistant_message_id, &blocks)
            .await
        {
            tracing::warn!(
                session_id = %self.session_id(),
                "failed to persist reasoning text (turn itself is saved): {e}"
            );
        }
    }

    /// Keep whether the tool calls behind a stored, finished answer worked. Best-effort: a failure
    /// here must not cost the answer. A call the engine could not read ran no tool and has no name,
    /// so it is left out.
    async fn persist_tool_outcomes(&self, assistant_message_id: &str, outcomes: &[ToolOutcome]) {
        if outcomes.is_empty() {
            return;
        }
        let named: Vec<ToolOutcome> = outcomes
            .iter()
            .filter(|outcome| !outcome.tool.is_empty())
            .cloned()
            .collect();
        let unnamed = outcomes.len() - named.len();
        match self
            .session_storage
            .add_tool_outcomes(&self.session_id(), assistant_message_id, &named)
            .await
        {
            Ok(kept) => tracing::info!(
                target: "giap::trace",
                kind = "tool_outcomes_kept",
                session_id = %self.session_id(),
                calls = outcomes.len(),
                unnamed,
                kept,
                "kept whether an answer's tool calls worked; none in a conversation that is nobody's"
            ),
            Err(e) => tracing::warn!(
                target: "giap::trace",
                kind = "tool_outcomes_not_kept",
                session_id = %self.session_id(),
                calls = outcomes.len(),
                error = %e,
                "could not keep whether an answer's tool calls worked; the answer itself is saved"
            ),
        }
    }

    /// Append the turn's Agent / Inference / Tool events; best-effort, never fails the turn.
    /// Metadata only (content lives in `session_messages`), so the events stay `Internal`.
    async fn record_turn_activity(
        &self,
        tool_names: &[String],
        usage: Option<(u32, u32)>,
        model_name: Option<&str>,
    ) {
        let Some(event_log) = &self.event_log else {
            return;
        };

        let mut events = Vec::with_capacity(2 + tool_names.len());

        events.push(
            Event::new(EventCategory::Agent, "agent.turn")
                .attr("tool_count", tool_names.len() as i64)
                .session(self.session_id())
                .sensitivity(PrivacySensitivity::Internal),
        );

        // The inference, when token usage was reported (chat_stream path).
        if let Some((prompt, completion)) = usage {
            let mut ev = Event::new(EventCategory::Inference, "inference.completion")
                .attr("prompt_tokens", prompt as i64)
                .attr("completion_tokens", completion as i64)
                .session(self.session_id())
                .sensitivity(PrivacySensitivity::Internal);
            if let Some(model) = model_name {
                ev = ev.attr("model", model);
            }
            events.push(ev);
        }

        for tool in tool_names {
            events.push(
                Event::new(EventCategory::Tool, "tool.call")
                    .attr("tool", tool.as_str())
                    .session(self.session_id())
                    .sensitivity(PrivacySensitivity::Internal),
            );
        }

        for event in events {
            if let Err(e) = event_log.append(event).await {
                tracing::warn!(error = %e, "failed to record turn activity event");
            }
        }
    }

    /// Best-effort: title an untitled session from its first user message with words in it,
    /// without an LLM.
    async fn ensure_session_title(&self) {
        // A missing session counts as untitled; the update is a no-op for it.
        if let Ok(session) = self.session_storage.get_session(&self.session_id()).await {
            if session.title.is_some() {
                return;
            }
        }

        let first_user_text = match self
            .session_storage
            .get_messages_paginated(&self.session_id(), 20, 0)
            .await
        {
            Ok(msgs) => msgs
                .into_iter()
                .find(|m| m.message.role == Role::User && !is_wordless(&m.message.content))
                .map(|m| m.message.content),
            Err(_) => None,
        };

        let Some(text) = first_user_text else {
            return;
        };

        let title = derive_title_from_text(&text);
        if title.is_empty() {
            return;
        }

        // Not `update_title`: that marks a human rename, which the idle re-titler won't touch.
        if let Err(e) = self
            .session_storage
            .set_derived_title(&self.session_id(), &title)
            .await
        {
            tracing::warn!(
                session_id = %self.session_id(),
                error = %e,
                "Failed to save derived session title"
            );
        } else {
            tracing::info!(
                session_id = %self.session_id(),
                title = %title,
                "Derived session title (deterministic fallback)"
            );
        }
    }

    /// Stream, speak and persist a confirmed turn; don't `speak()` the result again.
    /// Speculative transcripts must use the non-persisting `stream_response_inner` instead.
    pub async fn chat_stream_once(&self, message: String) -> Result<String> {
        let fired_at = std::time::Instant::now();
        self.ensure_session().await;
        let user_msg = ChatMessage::user(message.clone());
        let session_msg =
            SessionMessage::new(Uuid::new_v4().to_string(), self.session_id(), user_msg);
        self.session_storage
            .add_message(self.session_id(), session_msg)
            .await?;
        self.member_turn_saved().await;

        // Stream + speak (no persistence inside).
        let outcome = self
            .stream_response_inner(message.clone(), fired_at)
            .await?;
        // Cut off by the user: not a completed reply, so not persisted as one.
        if outcome.barged_in.is_some() {
            return Ok(outcome.text);
        }

        self.persist_assistant_response(
            &outcome.text,
            outcome.usage.as_ref(),
            self.take_turn_note(),
            &outcome.tool_outcomes,
        )
        .await?;
        self.maybe_generate_title(&message, &outcome.text).await;
        self.record_turn_outcome(&outcome).await;
        Ok(outcome.text)
    }

    /// Stream and speak a response with no persistence, so a speculative run can be discarded.
    /// `fired_at` is when inference was kicked off, for TTFT telemetry only.
    async fn stream_response_inner(
        &self,
        message: String,
        fired_at: std::time::Instant,
    ) -> Result<TurnOutcome> {
        // Held to the end, so nothing ends this reply early.
        let (_end, ended) = tokio::sync::oneshot::channel();
        self.stream_response_heard(message, Vec::new(), false, fired_at, ended)
            .await
    }

    /// Starts a reply in its own task. Nothing of it is saved until its request is confirmed.
    fn start_reply(
        &self,
        message: String,
        audio: Vec<crate::models::domain::message::AudioAttachment>,
        unrecognised_follow_up: bool,
        fired_at: std::time::Instant,
    ) -> RunningReply {
        let (end, ended) = tokio::sync::oneshot::channel();
        let svc = self.clone();
        let handle = tokio::spawn(async move {
            svc.stream_response_heard(message, audio, unrecognised_follow_up, fired_at, ended)
                .await
        });
        RunningReply { handle, end }
    }

    /// [`Self::stream_response_inner`] with the turn's recording for a model that hears it, and
    /// whether it went on in the waker's conversation in a voice nobody recognised.
    async fn stream_response_heard(
        &self,
        message: String,
        audio: Vec<crate::models::domain::message::AudioAttachment>,
        unrecognised_follow_up: bool,
        fired_at: std::time::Instant,
        mut ended: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<TurnOutcome> {
        self.ensure_session().await;
        let (profile_scope, profile_context) = self.turn_speaker().await;
        // Where an unrecognised wake counts as the member, saying it again would allow the change,
        // so refusing it here would protect nothing.
        let unknown_follow_up =
            unrecognised_follow_up && self.unrecognised_turn_scope().await.excludes_everything();
        if unknown_follow_up {
            tracing::info!(
                target: "giap::trace",
                kind = "voice_unknown_follow_up",
                "an unrecognised follow-up goes on as the waker's and changes no setting"
            );
        }
        // Only the voice loop reaches this, hence `voice_mode: true` (TTS-friendly prompt).
        let request = AgentRequest {
            // A heard turn's words are the recording; Whisper's guess at them stays out of the turn.
            message: match audio.is_empty() {
                true => message.clone(),
                false => String::new(),
            },
            session_id: self.session_id(),
            model_role: "chat".to_string(),
            images: Vec::new(),
            audio,
            voice_mode: true,
            canvas_mode: false,
            // The recognised speaker's, else the builder's (`Household` for voice).
            profile_scope,
            profile_context,
            tool_group_allowlist: None,
            warmup: false,
            suggestion_context: None,
            deep_research_task: None,
            deep_research_clarify: None,
            interview: None,
            device_place: None,
            device_locked: false,
            unattended: false,
            // Spoken in the room: no device sent it.
            from_visitor: false,
            unknown_follow_up,
        };

        // Clear interrupts once per turn, not per sentence, so a barge-in stops the whole reply.
        self.voice_output.begin_utterance();
        let _turn = TurnEnds(self.voice_output.clone());

        // ── Working tone ──────────────────────────────────────────────────
        // Plays from before inference until speech audio begins playback.
        let tone = Arc::new(std::sync::Mutex::new(WorkingTone::start(
            self.voice_output.clone(),
            self.thinking_tone,
        )));
        struct ToneStopper(Arc<std::sync::Mutex<WorkingTone>>);
        impl Drop for ToneStopper {
            fn drop(&mut self) {
                if let Ok(mut tone) = self.0.lock() {
                    tone.stop();
                }
            }
        }
        let _tone_stopper = ToneStopper(tone.clone());

        let mut stream = self.agent.chat_stream(request).await?;
        let mut turn_usage: Option<crate::models::ports::provider::UsageStats> = None;
        let mut turn_stats: Option<crate::shared::domain::turn_stats::TurnStats> = None;
        let mut full_text = String::new();
        let mut used_tool = false;
        let mut tool_outcomes: Vec<ToolOutcome> = Vec::new();
        let mut splitter = ReplySplitter::new();
        let mut spoken_first = false;
        let mut barge_in: Option<BargeInWatch> = None;
        let (barge_tx, mut barge_rx) = tokio::sync::oneshot::channel::<BargedIn>();
        let mut barge_tx = Some(barge_tx);
        // Raced against the whole stream, so the wake word also cuts a reply still being thought.
        let energy_barge_in = self.interrupt_watch.is_none();
        let watch = self.interrupt_watch.clone();
        let interrupted = async move {
            match watch {
                Some(watch) => watch.wait_for_interrupt().await,
                None => std::future::pending().await,
            }
        };
        let mut thought_filter = crate::models::services::thought_filter::ThoughtFilter::new();
        // Dropped with `speaking` on a barge-in, which stops synthesis and playback with it.
        let tone_for_start = tone.clone();
        let mut pipeline = SpeechPipeline::start(
            self.voice_output.clone(),
            self.spoken_observer.clone(),
            Some(Box::new(move || {
                tone_for_start.lock().unwrap().stop();
            })),
            None,
        );

        let speaking = async {
            loop {
                let mut units: Vec<SpeechUnit> = Vec::new();
                let mut done = false;
                let Some(event_result) = stream.next().await else {
                    break;
                };
                match event_result? {
                AgentStreamEvent::ToolCall { id, tool, .. } => {
                    used_tool = true;
                    // Shown, not spoken: the working tone covers tool use, and keeps playing.
                    self.emit_event(WorkflowEvent::ToolCall {
                        tool: tool.clone(),
                        id: id.clone(),
                    });
                    // The model has stopped writing for the tool: say what it wrote first.
                    units = splitter.pause();
                }
                AgentStreamEvent::Text { content } => {
                    // Strip all thinking/reasoning tags — not meant for TTS or transcript.
                    let content = thought_filter.push(&content);
                    if content.is_empty() {
                        continue;
                    }

                    if !spoken_first {
                        // User-perceived latency; the engine's own TTFT comes in `Done`.
                        tracing::debug!(
                            "[Q2-26 TTFT] {}ms from-fire",
                            fired_at.elapsed().as_millis()
                        );
                        self.emit_event(WorkflowEvent::StateChanged {
                            state: WorkflowState::Speak,
                        });
                        spoken_first = true;
                    }
                    // Emitted before buffering so text not yet spoken still reaches the UI.
                    self.emit_event(WorkflowEvent::Token {
                        content: content.clone(),
                    });
                    full_text.push_str(&content);
                    units = splitter.push(&content);
                }
                AgentStreamEvent::Done { usage, stats, .. } => {
                    turn_usage = usage;
                    turn_stats = stats;
                    // The filter's held-back tail goes into `full_text` too, or history drops it.
                    let tail = thought_filter.flush();
                    if !tail.is_empty() {
                        // UI transcripts are built from `Token`s only; `Speak` must come first.
                        if !spoken_first {
                            self.emit_event(WorkflowEvent::StateChanged {
                                state: WorkflowState::Speak,
                            });
                            spoken_first = true;
                        }
                        self.emit_event(WorkflowEvent::Token {
                            content: tail.clone(),
                        });
                        full_text.push_str(&tail);
                        units = splitter.push(&tail);
                    }
                    units.extend(splitter.finish());
                    done = true;
                }
                AgentStreamEvent::Error { content } => {
                    return Err(anyhow::anyhow!("Agent stream error: {}", content));
                }
                AgentStreamEvent::ToolResult {
                    id,
                    tool,
                    content,
                    outcome,
                    failed,
                    ..
                } => {
                    tool_outcomes.push(ToolOutcome::of(&id, &tool, failed, outcome.as_ref()));
                    self.note_turn_receipts(outcome.into_iter().collect());
                    // Not spoken; truncated so a huge payload cannot bloat one NDJSON line.
                    let content = truncate_tool_result(content);
                    self.emit_event(WorkflowEvent::ToolResult { tool, id, content });
                }
                AgentStreamEvent::Waiting { reason, content } => {
                    self.emit_event(WorkflowEvent::Waiting {
                        reason,
                        message: content,
                    });
                }
                AgentStreamEvent::Status { .. }
                | AgentStreamEvent::Thinking { .. }
                | AgentStreamEvent::ReviewStatus { .. }
                | AgentStreamEvent::ReviewRevision { .. }
                // The cap message itself arrives (and is spoken) as Text; this marker is for UIs.
                | AgentStreamEvent::TurnLimitReached { .. }
                // Never added to `full_text`: subagent activity stays out of the parent's history.
                | AgentStreamEvent::SubagentProgress { .. } => {
                    // Not spoken during streaming — informational only
                }
            }
                for unit in units {
                    if let Some(tx) = barge_tx.take().filter(|_| energy_barge_in) {
                        barge_in = self.watch_for_barge_in(tx);
                    }
                    if !pipeline.say(unit).await {
                        break;
                    }
                }
                if done {
                    break;
                }
            }

            // If the stream ended without Done, its filter tail must reach `full_text` here too.
            let tail = thought_filter.flush();
            let mut units = Vec::new();
            if !tail.is_empty() {
                if !spoken_first {
                    self.emit_event(WorkflowEvent::StateChanged {
                        state: WorkflowState::Speak,
                    });
                }
                self.emit_event(WorkflowEvent::Token {
                    content: tail.clone(),
                });
                full_text.push_str(&tail);
                units = splitter.push(&tail);
            }
            units.extend(splitter.finish());
            for unit in units {
                if let Some(tx) = barge_tx.take().filter(|_| energy_barge_in) {
                    barge_in = self.watch_for_barge_in(tx);
                }
                let _ = pipeline.say(unit).await;
            }

            pipeline.finish().await;

            // A turn that produced no speakable text still has to stop the tone.
            tone.lock().unwrap().stop();

            // Explicit drop: stop the barge-in watch now that TTS is done, after the tone.
            drop(barge_in.take());
            Ok::<(), anyhow::Error>(())
        };

        let barged_in = tokio::select! {
            biased;
            Ok(barged) = &mut barge_rx => Some(barged),
            interrupt = interrupted => Some(BargedIn {
                onset: interrupt.onset,
                // The watch's front end holds the mic for the whole session.
                hold: MicHold::none(),
                why: Some(interrupt.why),
            }),
            // Ended from outside; whoever asked reads what had been said and saves it as cut.
            Ok(()) = &mut ended => None,
            finished = speaking => {
                finished?;
                None
            }
        };
        if barged_in.is_some() {
            self.voice_output.stop_speaking();
        }

        Ok(TurnOutcome {
            text: full_text,
            usage: turn_usage,
            stats: turn_stats,
            total_latency_ms: fired_at.elapsed().as_millis() as u64,
            used_tool,
            tool_outcomes,
            barged_in,
        })
    }

    /// Record a turn's usage, metrics and summary line; failures are logged, never fatal.
    async fn record_turn_outcome(&self, outcome: &TurnOutcome) {
        if let Some(usage) = &outcome.usage {
            if let Err(e) = self
                .session_storage
                .increment_usage(
                    &self.session_id(),
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    self.model_name.as_deref(),
                )
                .await
            {
                tracing::warn!("failed to increment session usage: {e}");
            }
        }
        if let (Some(telemetry), Some(stats)) = (&self.telemetry, &outcome.stats) {
            let turn_number = telemetry
                .get_turns(&self.session_id())
                .await
                .map(|v| v.len() as u32)
                .unwrap_or(0)
                + 1;
            let metrics = crate::security::domain::turn_metrics::TurnMetrics {
                session_id: self.session_id(),
                turn_number,
                prompt_tokens: stats.prompt_tokens,
                completion_tokens: stats.completion_tokens,
                ttft_ms: stats.ttft_ms.unwrap_or(outcome.total_latency_ms),
                total_latency_ms: outcome.total_latency_ms,
                tool_name: None,
                tool_latency_ms: None,
                tool_cache_hit: None,
                context_utilization_pct: stats.context_pct().unwrap_or(0.0),
                model_name: self.model_name.clone().unwrap_or_default(),
                timestamp: chrono::Utc::now().to_rfc3339(),
                prefill_ms: stats.prefill_ms,
                model_load_ms: stats.model_load_ms,
                decode_tok_per_sec: stats.decode_tok_per_sec,
                prefill_tok_per_sec: stats.prefill_tok_per_sec,
                prefilled_tokens: Some(stats.prefilled_tokens),
                reused_prefix_tokens: stats.reused_prefix_tokens,
                context_limit_tokens: stats.context_limit_tokens,
                reasoning_tokens: stats.reasoning_tokens,
                reengagements: Some(stats.reengagements),
                inference_count: Some(stats.inference_count),
            };
            if let Err(e) = telemetry.record_turn(metrics).await {
                tracing::debug!("failed to record voice turn metrics: {e}");
            }
        }
        self.print_turn_summary(outcome);
    }

    /// One console line per turn; suppressed in `--json-events` mode (NDJSON-only stdout).
    fn print_turn_summary(&self, outcome: &TurnOutcome) {
        if !self.stdout_diagnostics {
            return;
        }
        let Some(stats) = &outcome.stats else {
            return;
        };
        let mut parts: Vec<String> = Vec::new();
        if let Some(ttft) = stats.ttft_ms {
            parts.push(format!("ttft {ttft}ms"));
        }
        // Prefilled tokens, not prompt size: only the former matches the prefill time.
        match (stats.prefill_ms, stats.prefill_tok_per_sec) {
            (Some(prefill), Some(rate)) => parts.push(format!(
                "prefill {} of {} tok in {:.1}s ({:.0} tok/s)",
                stats.prefilled_tokens,
                stats.prompt_tokens,
                prefill as f32 / 1000.0,
                rate
            )),
            // No rate: nothing prefilled, or no measurable time. Only the former is "all cached".
            (Some(prefill), None) => parts.push(format!(
                "prefill {} of {} tok in {:.1}s{}",
                stats.prefilled_tokens,
                stats.prompt_tokens,
                prefill as f32 / 1000.0,
                if stats.prefilled_tokens == 0 {
                    " (all cached)"
                } else {
                    ""
                }
            )),
            _ => parts.push(format!("prompt {} tok", stats.prompt_tokens)),
        }
        if let Some(reused) = stats.reused_prefix_tokens {
            parts.push(format!("reused {reused} tok"));
        }
        if let (Some(decode), Some(rate)) = (stats.decode_ms, stats.decode_tok_per_sec) {
            parts.push(format!(
                "decode {} tok in {:.1}s ({:.1} tok/s)",
                stats.completion_tokens,
                decode as f32 / 1000.0,
                rate
            ));
        }
        // Separate from decode: this is GIAP's count of the thinking channel, not the engine's.
        if let Some(reasoning) = stats.reasoning_tokens {
            parts.push(format!("reasoning {reasoning} tok"));
        }
        if let (Some(used), Some(limit)) = (stats.context_used_tokens, stats.context_limit_tokens) {
            parts.push(format!(
                "ctx {used}/{limit} ({:.0}%)",
                stats.context_pct().unwrap_or(0.0)
            ));
        }
        if let Some(load) = stats.model_load_ms {
            if load > 0 {
                parts.push(format!("load {:.1}s", load as f32 / 1000.0));
            }
        }
        if stats.inference_count > 1 {
            parts.push(format!("{} inferences", stats.inference_count));
        }
        if !parts.is_empty() {
            println!("  [turn] {}", parts.join(" | "));
        }
    }

    /// Persist one assistant message; separate so a speculative turn persists only once confirmed.
    async fn persist_assistant_response(
        &self,
        full_text: &str,
        usage: Option<&crate::models::ports::provider::UsageStats>,
        note: MessageNote,
        tool_outcomes: &[ToolOutcome],
    ) -> Result<()> {
        let assistant_msg = ChatMessage::assistant(full_text.to_string());
        let assistant_id = Uuid::new_v4().to_string();
        let session_msg =
            SessionMessage::new(assistant_id.clone(), self.session_id(), assistant_msg)
                .with_token_counts(
                    usage.map(|u| u.prompt_tokens),
                    usage.map(|u| u.completion_tokens),
                )
                // `persist_assistant_turn`'s tuple can't carry this: its rows stay NULL, not zero.
                .with_reasoning_tokens(usage.and_then(|u| u.reasoning_tokens))
                .with_note(note);
        self.session_storage
            .add_message(self.session_id(), session_msg)
            .await?;
        // Must drain: the voice loop reuses one service, so leftovers would reach the next turn.
        self.persist_thinking_blocks(&assistant_id).await;
        self.persist_tool_outcomes(&assistant_id, tool_outcomes)
            .await;
        Ok(())
    }

    /// Saves the confirmed request before its reply is awaited. A failure, or a wait longer than
    /// [`REQUEST_SAVED_WITHIN`], is logged and tried once more when the turn ends, so a busy
    /// database does not keep the person waiting for an answer.
    async fn keep_request(&self, message: &str, recording: Option<AudioAttachment>) -> KeptRequest {
        let mut request = KeptRequest {
            id: Uuid::new_v4().to_string(),
            text: message.to_string(),
            recording,
            saved: false,
        };
        let saving = self.save_request(&mut request);
        let failure = match tokio::time::timeout(REQUEST_SAVED_WITHIN, saving).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(_) => Some("the database is busy".to_string()),
        };
        if let Some(error) = failure {
            tracing::warn!(%error, "voice: could not save the request before its reply; will try again");
        }
        request
    }

    /// Stores the request unless it already is, making its session first: the last try, at the
    /// end of the turn, may be the first that a busy database lets through.
    async fn save_request(&self, request: &mut KeptRequest) -> Result<()> {
        if request.saved {
            return Ok(());
        }
        self.ensure_session().await;
        // Before the words: a turn cut at once would leave them in a conversation that is no one's.
        if self.voice_identity.is_some() {
            let who = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(who) = who {
                self.mark_session_as(&who.profile_id).await;
            }
        }
        let row = SessionMessage::new(
            request.id.clone(),
            self.session_id(),
            ChatMessage::user(request.text.clone()),
        )
        .with_note(MessageNote {
            spoken: true,
            ..MessageNote::default()
        });
        if let Err(e) = self
            .session_storage
            .add_message(self.session_id(), row)
            .await
        {
            // The row is written before the session is touched, so it can be there all the same.
            let there = self.session_storage.get_messages(&self.session_id()).await;
            if !there.is_ok_and(|all| all.iter().any(|m| m.id == request.id)) {
                return Err(e.into());
            }
        }
        request.saved = true;
        Ok(())
    }

    /// Keeps the words the model was given in place of `recording` in the note of the message stored
    /// as `message_id`, and says whether there were any.
    pub async fn keep_words_used_for(&self, recording: &AudioAttachment, message_id: &str) -> bool {
        let Some(heard) = self.agent.words_used_for(recording) else {
            return false;
        };
        let note = MessageNote {
            heard: Some(heard),
            ..Default::default()
        };
        let kept = self
            .session_storage
            .set_message_note(&self.session_id(), message_id, &note)
            .await;
        if let Err(e) = &kept {
            tracing::warn!(error = %e, "could not keep the words made out in a voice note");
        }
        kept.is_ok()
    }

    /// The note of a spoken request's row, with the words the model was given in place of its
    /// recording, when there were any.
    fn request_note(&self, request: &KeptRequest) -> MessageNote {
        MessageNote {
            spoken: true,
            heard: request
                .recording
                .as_ref()
                .and_then(|clip| self.agent.words_used_for(clip)),
            ..MessageNote::default()
        }
    }

    /// Puts those words on the saved request and tells the shell, once its turn is over: until then
    /// the model may not have been given any. A failure costs only the line under the request.
    async fn keep_request_words(&self, request: &KeptRequest) {
        let note = self.request_note(request);
        let Some(text) = note.heard.as_ref().map(|heard| heard.text.clone()) else {
            return;
        };
        if let Err(e) = self
            .session_storage
            .set_message_note(&self.session_id(), &request.id, &note)
            .await
        {
            tracing::warn!(error = %e, "voice: could not keep the words made out in a request");
        }
        self.emit_event(WorkflowEvent::Heard { text });
    }

    /// Saves a finished turn's reply under its request, once.
    async fn persist_confirmed_turn(
        &self,
        request: &mut KeptRequest,
        response_text: &str,
        usage: Option<&crate::models::ports::provider::UsageStats>,
        tool_outcomes: &[ToolOutcome],
    ) -> Result<()> {
        // Taken even when nothing is saved, or the next reply would claim it.
        let note = self.take_turn_note();
        self.save_request(request).await?;
        self.member_turn_saved().await;
        self.keep_request_words(request).await;

        self.persist_assistant_response(response_text, usage, note, tool_outcomes)
            .await?;
        // LLM title when a provider exists; else the derived fallback, which no-ops once titled.
        self.maybe_generate_title(&request.text, response_text)
            .await;
        self.ensure_session_title().await;
        Ok(())
    }

    /// Saves what a turn ended early had come to, marked as interrupted: the reply as far as it was
    /// written, or, when there was none, the mark on the request itself. `stopped_by` is set when the
    /// session ended with the turn: a request the pond's own stop left without a word is not marked,
    /// so the reliability report counts it as one that went without a reply.
    async fn keep_cut_turn(
        &self,
        mut request: KeptRequest,
        outcome: Option<TurnOutcome>,
        stopped_by: Option<StopReason>,
    ) {
        // Taken even when nothing is saved, or the next reply would claim them.
        let note = MessageNote {
            interrupted: true,
            ..self.take_turn_note()
        };
        let text = outcome.as_ref().map_or("", |o| o.text.as_str());
        let replied = !text.trim().is_empty() || !note.receipts.is_empty();
        let kept = async {
            self.save_request(&mut request).await?;
            self.member_turn_saved().await;
            self.keep_request_words(&request).await;
            if replied {
                let usage = outcome.as_ref().and_then(|o| o.usage.as_ref());
                self.persist_assistant_response(text, usage, note, &[])
                    .await
            } else {
                // Nothing said, so its reasoning has no reply to sit under and must not reach the next.
                self.thinking_blocks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                if stopped_by == Some(StopReason::Shutdown) {
                    return Ok(());
                }
                let asked = self.request_note(&request);
                let note = MessageNote {
                    spoken: asked.spoken,
                    heard: asked.heard,
                    ..note
                };
                self.session_storage
                    .set_message_note(&self.session_id(), &request.id, &note)
                    .await
                    .map_err(Into::into)
            }
        }
        .await;
        if let Err(e) = kept {
            tracing::warn!(error = %e, "voice: could not save an interrupted turn");
            self.emit_event(WorkflowEvent::Error {
                message: format!("failed to persist turn: {e}"),
            });
            return;
        }
        // The derived title only: a model writing one would keep the person waiting to be heard.
        self.ensure_session_title().await;
        if let Some(outcome) = &outcome {
            self.record_turn_outcome(outcome).await;
        }
        tracing::info!(
            target: "giap::trace",
            kind = "voice_turn_interrupted",
            replied,
            chars = text.chars().count(),
            stopped_by = ?stopped_by,
            "an interrupted turn was kept"
        );
    }

    /// Listen while speculatively streaming a non-persisting reply to the provisional transcript.
    /// The caller must persist the job's result only if its `spec_transcript` is the final one.
    async fn listen_with_speculative_chat(
        &self,
    ) -> Result<(Option<String>, Option<SpeculativeReply>)> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SpeculativeSignal>();
        let callback: Box<dyn Fn(SpeculativeSignal) + Send + Sync> = Box::new(move |signal| {
            let _ = tx.send(signal);
        });

        let listen_fut = self.voice_input.listen_with_speculative(callback);
        tokio::pin!(listen_fut);

        // Keeps the fired-on transcript so `run_loop` can match it to the final one.
        let mut speculative = SpeculativeJob {
            job: None,
            voice_output: self.voice_output.clone(),
        };

        loop {
            tokio::select! {
                result = &mut listen_fut => {
                    let transcript = result?;
                    return Ok((transcript, speculative.job.take()));
                }
                Some(signal) = rx.recv() => {
                    match signal {
                        SpeculativeSignal::Ready(text)
                            if !text.is_empty() && !is_dismissal_or_exit_phrase(&text) =>
                        {
                            // Non-persisting: a wrong provisional transcript leaves no turn.
                            let reply = self.start_reply(
                                text.clone(),
                                Vec::new(),
                                false,
                                std::time::Instant::now(),
                            );
                            speculative.job = Some((text, reply));
                        }
                        // Empty / dismissal / exit — let run_loop handle it normally.
                        SpeculativeSignal::Ready(_) => {}
                        SpeculativeSignal::Invalidated => {
                            // Speech resumed: abort the job and silence anything it started.
                            if let Some((_, reply)) = speculative.job.take() {
                                reply.handle.abort();
                                self.voice_output.stop_speaking();
                                self.voice_output.stop_thinking_tone();
                            }
                        }
                    }
                }
            }
        }
    }

    /// Wait for the wake word, retrying a missing mic up to [`MIC_RETRY_BUDGET`] times.
    /// Each failure is printed: silently not listening looks like hearing nothing.
    async fn wait_for_activation_resiliently(&self) -> Result<WakeWordActivation> {
        let mut last_error = None;

        for attempt in 1..=MIC_RETRY_BUDGET {
            match self
                .wake_word_detector
                .wait_for_activation_with_audio()
                .await
            {
                Ok(activation) => return Ok(activation),
                Err(e) => {
                    tracing::warn!(
                        attempt,
                        budget = MIC_RETRY_BUDGET,
                        "microphone unavailable: {e}"
                    );
                    if self.stdout_diagnostics {
                        println!("  microphone unavailable ({e}) — retrying");
                    }
                    last_error = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(
                        MIC_RETRY_BACKOFF_MS * attempt as u64,
                    ))
                    .await;
                }
            }
        }

        Err(last_error
            .unwrap_or_else(|| anyhow::anyhow!("microphone unavailable"))
            .context("the microphone did not become available; voice mode cannot continue"))
    }

    /// Run the interactive Wait → Listen → Thinking → Speak loop.
    pub async fn run_loop(&self) -> Result<()> {
        // Wake word for the first turn, and again after any turn where nothing was heard.
        let mut first_turn = true;

        // Text captured by a wake-word interrupt; the next iteration skips listening for it.
        let mut pending_input: Option<String> = None;

        // Follow-ups in a row, since the last wake, that nothing shows were understood.
        let mut unheard_follow_ups = 0;

        // The assistant's last spoken reply; used to ignore its own echo if heard back.
        let mut last_spoken: Option<String> = None;

        // Human-facing stdout; suppressed in `--json-events` mode, where stdout is NDJSON only.
        macro_rules! diag {
            ($($arg:tt)*) => {
                if self.stdout_diagnostics {
                    println!($($arg)*);
                }
            };
        }
        macro_rules! diag_inline {
            ($($arg:tt)*) => {
                if self.stdout_diagnostics {
                    print!($($arg)*);
                    let _ = io::stdout().flush();
                }
            };
        }
        // Leaves the loop; `run_chat` then releases the microphone and the process exits 0.
        macro_rules! end_session {
            ($reason:expr) => {{
                let reason: StopReason = $reason;
                self.emit_event(WorkflowEvent::Exit {
                    reason: reason.as_exit_reason().to_string(),
                });
                diag!("\n  session stopped");
                break;
            }};
        }

        loop {
            // A stop that came in during a persist or a farewell is honoured once that work is done.
            if let Some(reason) = self.stop_requested() {
                end_session!(reason);
            }

            // Subscribed before listening: a speculative reply can start speaking, and be
            // interrupted, while the listen is still running.
            let interrupted_while_listening = self.interrupt_signal();
            let follow_up = !first_turn && pending_input.is_none();

            // `speculative`: a (provisional transcript, job) already streaming a reply.
            let (input, speculative) = if let Some(text) = pending_input.take() {
                // Interrupt text: skip listening, but still emit Listen for the UI.
                self.emit_event(WorkflowEvent::StateChanged {
                    state: WorkflowState::Listen,
                });
                (Some(text), None)
            } else if first_turn {
                // ── Wait for wake word ──
                self.emit_event(WorkflowEvent::StateChanged {
                    state: WorkflowState::Wait,
                });
                // A detector that does not wait has nothing to announce.
                let prompt = self.wake_word_detector.activation_prompt();
                if !prompt.is_empty() {
                    diag!("\n  {prompt}");
                }

                // A mic that fails to open must not end the session; devices come and go.
                let activation = match self
                    .unless_stopped(self.wait_for_activation_resiliently())
                    .await
                {
                    Err(reason) => end_session!(reason),
                    Ok(Ok(a)) => a,
                    Ok(Err(e)) => {
                        self.emit_event(WorkflowEvent::Exit {
                            reason: "microphone_unavailable".to_string(),
                        });
                        return Err(e);
                    }
                };
                self.note_waker(activation.speaker.clone()).await;
                if self.interrupt_watch.is_some() {
                    self.emit_event(WorkflowEvent::Wake {
                        who: activation.speaker.clone(),
                    });
                }

                // ── Listen (one-breath or fresh recording) ──
                self.emit_event(WorkflowEvent::StateChanged {
                    state: WorkflowState::Listen,
                });
                diag_inline!("  {}", self.voice_input.prompt());

                if let Some(wav) = activation.captured_audio {
                    self.voice_input.prime_with_captured(wav);
                }

                match self
                    .unless_stopped(self.listen_with_speculative_chat())
                    .await
                {
                    Err(reason) => end_session!(reason),
                    Ok(heard) => heard?,
                }
            } else {
                // ── Conversational turn — listen without wake word ──
                self.emit_event(WorkflowEvent::StateChanged {
                    state: WorkflowState::Listen,
                });
                diag!("\n  listening");

                match self
                    .unless_stopped(self.listen_with_speculative_chat())
                    .await
                {
                    Err(reason) => end_session!(reason),
                    Ok(heard) => heard?,
                }
            };

            // Every early exit (no speech / dismissal / exit) must abort a live speculative job.
            let abort_speculative = |spec: Option<SpeculativeReply>| {
                if let Some((_, reply)) = spec {
                    reply.handle.abort();
                    self.voice_output.stop_speaking();
                    self.voice_output.stop_thinking_tone();
                }
            };

            let input = match input {
                None if first_turn => {
                    // Stdin EOF — exit the loop
                    abort_speculative(speculative);
                    self.emit_event(WorkflowEvent::Exit {
                        reason: "stdin_eof".to_string(),
                    });
                    diag!("\n  end of input");
                    break;
                }
                None => {
                    // Conversational mode, no speech — reset to wake word
                    abort_speculative(speculative);
                    diag!("  nothing heard");
                    first_turn = true;
                    continue;
                }
                Some(text) if text.is_empty() => {
                    // Empty transcription — fall back to wake word mode
                    abort_speculative(speculative);
                    if !first_turn {
                        diag!("  nothing heard");
                    }
                    first_turn = true;
                    continue;
                }
                Some(text) => {
                    // A turn opened by the wake word is a new request, however its words compare.
                    // The mark of a recording is no words, so it echoes nothing.
                    let echo_of = last_spoken
                        .as_ref()
                        .filter(|_| !first_turn && text != UNWORDED_SPEECH);
                    if let Some(spoken) = echo_of {
                        if pond_voice::text::is_echo_transcript(&text, spoken) {
                            tracing::info!(
                                input = %text,
                                spoken = %spoken,
                                "chat: input is an echo of the assistant's previous reply, ignored"
                            );
                            abort_speculative(speculative);
                            if !first_turn {
                                diag!("  nothing heard");
                            }
                            first_turn = true;
                            continue;
                        }
                    }
                    text
                }
            };

            // ── Voice-loop control (dismissal / exit) — single source of truth ──
            match classify_voice_command(&input) {
                // Dismissal / sleep → speak farewell, return to wake word.
                VoiceCommand::Dismissal => {
                    abort_speculative(speculative);
                    let farewell = "Until next time. Just say my name when you need me.";
                    diag!("  {}", farewell);
                    self.report_spoken(farewell);
                    last_spoken = Some(farewell.to_string());
                    if let Err(e) = self.voice_output.speak(farewell).await {
                        tracing::warn!("TTS farewell failed: {}", e);
                    }
                    first_turn = true;
                    continue;
                }
                // Hard exit → terminate the voice loop entirely.
                VoiceCommand::Exit => {
                    abort_speculative(speculative);
                    let farewell = "Goodbye! I'll be here whenever you need me.";
                    diag!("  {}", farewell);
                    self.report_spoken(farewell);
                    if let Err(e) = self.voice_output.speak(farewell).await {
                        tracing::warn!("TTS farewell failed: {}", e);
                    }
                    self.emit_event(WorkflowEvent::Exit {
                        reason: "dismissed".to_string(),
                    });
                    break;
                }
                VoiceCommand::Normal => {}
            }

            let unworded = input == UNWORDED_SPEECH;
            let unrecognised_follow_up = self.voice_input.take_unrecognised_follow_up();

            // ── Phantom-turn gate ───────────────────────────────────────────
            // Reuse the speculative job only if its transcript matches: one persisted turn each. It
            // was begun as the waker's own, so never for a voice nobody recognised.
            let reusable_speculative = match speculative {
                Some((spec_transcript, reply))
                    if spec_transcript == input && !unworded && !unrecognised_follow_up =>
                {
                    Some(reply)
                }
                Some((_, reply)) => {
                    // Mismatch: abort and silence the job; nothing was persisted.
                    reply.handle.abort();
                    self.voice_output.stop_speaking();
                    self.voice_output.stop_thinking_tone();
                    None
                }
                None => None,
            };

            // Taken every turn, so a recording never rides a later turn than its own.
            let heard_audio = self.voice_input.take_heard_audio();
            let voiced_ms = heard_audio.as_ref().and_then(|heard| heard.voiced_ms);
            let audio = match reusable_speculative {
                Some(_) => Vec::new(),
                None => self.heard_audio_for_turn(heard_audio, &input).await,
            };
            if unworded && audio.is_empty() {
                // Neither words nor a recording: there is nothing to ask the model.
                tracing::warn!(
                    target: "giap::trace",
                    kind = "voice_turn_unheard",
                    voiced_ms,
                    "speech nobody worded has no model to hear it; no turn is made"
                );
                diag!("  nothing heard");
                first_turn = true;
                continue;
            }

            // Conversation is active — subsequent turns skip the wake word
            first_turn = false;

            // NDJSON `transcript` before the LLM starts; `UserInput` is kept for the tracing hook.
            self.emit_event(WorkflowEvent::Transcript {
                text: input.clone(),
            });
            self.emit_event(WorkflowEvent::UserInput(input.clone()));

            // Only a reused reply was audible during the listen; otherwise an Interrupt then was idle.
            let interrupted = if reusable_speculative.is_some() {
                interrupted_while_listening
            } else {
                self.interrupt_signal()
            };

            // ── Thinking → Speak (streaming), with wake-word interrupt ──
            // Not over a reused reply already speaking: the shell would hide its Interrupt button.
            let already_speaking = reusable_speculative.is_some()
                && self.speaking.load(std::sync::atomic::Ordering::SeqCst);
            if !already_speaking {
                self.emit_event(WorkflowEvent::StateChanged {
                    state: WorkflowState::Thinking,
                });
            }

            let recording = unworded_note(&audio).cloned();
            // After `Thinking`, on which a room takes the model for this turn.
            let mut request = self.keep_request(&input, recording).await;

            let mut reply = reusable_speculative.unwrap_or_else(|| {
                self.start_reply(
                    input.clone(),
                    audio,
                    unrecognised_follow_up,
                    std::time::Instant::now(),
                )
            });

            // ── InstantActivation race guard ─────────────────────────────────
            // `InstantActivation` would win the race and abort every turn, so it never races.
            enum Raced {
                Turn(std::result::Result<Result<TurnOutcome>, tokio::task::JoinError>),
                Stop(StopReason),
                Interrupted,
                Wake(Result<WakeWordActivation>),
            }
            // Scoped so the wake detector is dropped, and lets go of the mic, before any
            // follow-up capture below.
            let raced = {
                let wake_fut = async {
                    if self.wake_word_detector.supports_interruption() {
                        self.wake_word_detector
                            .wait_for_activation_with_audio()
                            .await
                    } else {
                        std::future::pending().await
                    }
                };
                tokio::pin!(wake_fut);
                tokio::pin!(interrupted);

                // Biased so a turn that already finished is saved as finished rather than as cut by
                // a stop or interrupt in the same tick.
                tokio::select! {
                    biased;
                    chat_result = &mut reply.handle => Raced::Turn(chat_result),
                    reason = self.stop_signal() => Raced::Stop(reason),
                    () = &mut interrupted => Raced::Interrupted,
                    wake_result = &mut wake_fut => Raced::Wake(wake_result),
                }
            };

            match raced {
                // Ended like a wake-word interrupt: kept as interrupted, straight back to Listen.
                Raced::Turn(Ok(Ok(TurnOutcome {
                    barged_in: Some(barged),
                    text,
                    usage,
                    stats,
                    total_latency_ms,
                    used_tool,
                    tool_outcomes: _,
                }))) => {
                    diag!("\n  interrupted");
                    self.voice_output.stop_thinking_tone();
                    if let Some(why) = barged.why {
                        self.emit_event(WorkflowEvent::Interrupt { why });
                    }
                    // The capture below reaches back to the onset, so this loses no words.
                    let outcome = TurnOutcome {
                        text,
                        usage,
                        stats,
                        total_latency_ms,
                        used_tool,
                        tool_outcomes: Vec::new(),
                        barged_in: None,
                    };
                    self.keep_cut_turn(request, Some(outcome), None).await;
                    self.emit_event(WorkflowEvent::StateChanged {
                        state: WorkflowState::Listen,
                    });
                    diag_inline!("  {}", self.voice_input.prompt());

                    // The user is mid-sentence: capture from when they started, not from now.
                    self.voice_input.prime_with_onset(barged.onset);
                    let heard = self.unless_stopped(self.voice_input.listen()).await;
                    // Only now: the capture has its own claim, so releasing this can't close it.
                    drop(barged.hold);

                    match heard {
                        Err(reason) => end_session!(reason),
                        Ok(Ok(Some(new_text))) if !new_text.is_empty() => {
                            pending_input = Some(new_text);
                        }
                        _ => {
                            diag!("  nothing heard");
                            first_turn = true;
                        }
                    }
                }
                Raced::Turn(chat_result) => {
                    let mut asked = false;
                    let mut used_tool = false;
                    if let Ok(Ok(outcome)) = &chat_result {
                        last_spoken = Some(outcome.text.clone());
                        asked = pond_voice::text::asks_for_an_answer(&outcome.text);
                        used_tool = outcome.used_tool;
                    }
                    unheard_follow_ups = match follow_up && unworded && !used_tool {
                        true => unheard_follow_ups + 1,
                        false => 0,
                    };
                    let most = match voiced_ms.is_some_and(|voiced| voiced < CLEAR_SPEECH_MS) {
                        true => DOUBTFUL_FOLLOW_UPS,
                        false => WORDLESS_FOLLOW_UPS,
                    };
                    let kept = self
                        .finalize_confirmed_turn(chat_result, &mut request)
                        .await;
                    // A room keeps talking after a reply; only an asked question expects an answer,
                    // and noise answers every "say it again?" until something stops asking.
                    let listening = kept && asked && unheard_follow_ups < most;
                    tracing::info!(
                        target: "giap::trace",
                        kind = "voice_follow_up",
                        listening,
                        asked,
                        unheard_follow_ups,
                        "after a reply, the next listen needs the wake word unless the reply asked"
                    );
                    first_turn = !listening;
                }
                Raced::Stop(reason) => {
                    let outcome = self.end_turn(reply).await;
                    self.keep_cut_turn(request, outcome, Some(reason)).await;
                    end_session!(reason);
                }
                Raced::Interrupted => {
                    diag!("\n  interrupted");
                    let outcome = self.end_turn(reply).await;
                    if self.interrupt_watch.is_some() {
                        self.emit_event(WorkflowEvent::Interrupt {
                            why: InterruptReason::Button,
                        });
                    }
                    self.keep_cut_turn(request, outcome, None).await;
                    // Back to the wake word: an interrupt asks for quiet, not a new recording.
                    first_turn = true;
                }
                Raced::Wake(wake_result) => {
                    diag!("\n  interrupted");
                    let ending = async {
                        let outcome = self.end_turn(reply).await;
                        self.keep_cut_turn(request, outcome, None).await;
                    };

                    // Stash the new speech for the next iteration, which keeps it interruptible.
                    match wake_result {
                        Ok(activation) => {
                            self.emit_event(WorkflowEvent::StateChanged {
                                state: WorkflowState::Listen,
                            });
                            diag_inline!("  {}", self.voice_input.prompt());

                            if let Some(wav) = activation.captured_audio {
                                self.voice_input.prime_with_captured(wav);
                            }

                            // Together, the silencing first: the person may still be speaking, and
                            // what they say while the old turn is put away must be heard.
                            let ((), heard) = tokio::join!(
                                ending,
                                self.unless_stopped(self.voice_input.listen())
                            );
                            match heard {
                                Err(reason) => end_session!(reason),
                                Ok(Ok(Some(new_text))) if !new_text.is_empty() => {
                                    pending_input = Some(new_text);
                                }
                                _ => {
                                    // No speech after interrupt — return to wake word mode
                                    diag!("  nothing heard");
                                    first_turn = true;
                                }
                            }
                        }
                        Err(e) => {
                            ending.await;
                            tracing::warn!("Wake word interrupt error: {}", e);
                            first_turn = true;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Persist a finished turn once, then emit its events; `false` means reset to wake word.
    /// A persist failure keeps the conversation (the reply was heard) but skips `TurnComplete`.
    async fn finalize_confirmed_turn(
        &self,
        chat_result: std::result::Result<Result<TurnOutcome>, tokio::task::JoinError>,
        request: &mut KeptRequest,
    ) -> bool {
        match chat_result {
            Ok(Ok(outcome)) => {
                let response_text = outcome.text.clone();
                if let Err(e) = self
                    .persist_confirmed_turn(
                        request,
                        &response_text,
                        outcome.usage.as_ref(),
                        &outcome.tool_outcomes,
                    )
                    .await
                {
                    // E.g. SQLITE_BUSY: serve and the child both write the WAL.
                    tracing::warn!("Failed to persist confirmed turn: {}", e);
                    self.emit_event(WorkflowEvent::Error {
                        message: format!("failed to persist turn: {e}"),
                    });
                    return true;
                }
                self.record_turn_outcome(&outcome).await;
                self.emit_event(WorkflowEvent::AgentOutput(response_text));
                self.emit_event(WorkflowEvent::TurnComplete {
                    session_id: self.session_id(),
                });
                true
            }
            Ok(Err(e)) => {
                eprintln!("  ❌ Error: {}", e);
                self.keep_failed_request(request).await;
                self.emit_event(WorkflowEvent::Error {
                    message: e.to_string(),
                });
                false
            }
            Err(join_err) => {
                eprintln!("  ❌ Error: {}", join_err);
                self.keep_failed_request(request).await;
                self.emit_event(WorkflowEvent::Error {
                    message: join_err.to_string(),
                });
                false
            }
        }
    }

    /// A request whose reply failed stays as asked, with no reply, as a typed one does. What its
    /// tools had set by then is kept under it, or the next reply would claim it.
    async fn keep_failed_request(&self, request: &mut KeptRequest) {
        let note = self.take_turn_note();
        if let Err(e) = self.save_request(request).await {
            tracing::warn!(error = %e, "voice: could not save the request of a failed turn");
            return;
        }
        self.keep_request_words(request).await;
        if !note.receipts.is_empty() {
            if let Err(e) = self.persist_assistant_response("", None, note, &[]).await {
                tracing::warn!(error = %e, "voice: could not save what a failed turn had set");
            }
        }
        self.ensure_session_title().await;
    }

    /// Trace a workflow event, then forward it to the optional sink.
    fn emit_event(&self, event: WorkflowEvent) {
        match &event {
            WorkflowEvent::StateChanged { state } => {
                tracing::debug!("Workflow state: {}", state);
                self.speaking.store(
                    *state == WorkflowState::Speak,
                    std::sync::atomic::Ordering::SeqCst,
                );
                if let Some(observer) = &self.state_observer {
                    observer(*state);
                }
            }
            WorkflowEvent::UserInput(text) => {
                tracing::debug!("User input: {}", text);
            }
            WorkflowEvent::AgentOutput(text) => {
                tracing::debug!("Agent output: {}", text);
            }
            WorkflowEvent::Exit { reason } => {
                tracing::debug!("Workflow exit requested: {}", reason);
            }
            WorkflowEvent::Ready { session_id } => {
                tracing::debug!(session_id = %session_id, "Voice session ready");
            }
            WorkflowEvent::Warmup { state } => {
                tracing::debug!("Prefix warm-up: {}", state);
            }
            WorkflowEvent::Transcript { text } => {
                tracing::debug!("Transcript: {}", text);
            }
            WorkflowEvent::Token { .. } => {
                // High-frequency — do not trace per-token.
            }
            WorkflowEvent::ToolCall { tool, id } => {
                tracing::debug!(tool = %tool, id = %id, "Tool call");
            }
            WorkflowEvent::ToolResult { tool, id, .. } => {
                tracing::debug!(tool = %tool, id = %id, "Tool result");
            }
            WorkflowEvent::TurnComplete { session_id } => {
                tracing::debug!(session_id = %session_id, "Turn complete");
            }
            WorkflowEvent::Error { message } => {
                tracing::debug!("Workflow error: {}", message);
            }
            WorkflowEvent::Waiting { reason, .. } => {
                tracing::debug!(reason = reason.as_str(), "Turn waiting");
            }
            WorkflowEvent::AudioLevel { .. } => {
                // High-frequency — do not trace per-level (same as Token).
            }
            WorkflowEvent::Wake { who } => {
                tracing::debug!(
                    who = who.as_ref().map(|w| w.profile_id.as_str()),
                    "Wake word heard"
                );
            }
            WorkflowEvent::Heard { text } => {
                tracing::debug!(
                    chars = text.chars().count(),
                    "Request went to the model as words"
                );
            }
            WorkflowEvent::Interrupt { why } => {
                tracing::debug!(why = ?why, "Turn interrupted");
            }
        }

        if let Some(sink) = &self.event_sink {
            sink(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::mocks::mock_provider::MockProvider;
    use crate::shared::mocks::mock_agent::MockAgent;
    use crate::user_data::mocks::mock_session::InMemorySessionStorage;

    #[tokio::test]
    async fn chat_once_returns_echo() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        let result = service.chat_once("Hello!".to_string()).await.unwrap();
        assert_eq!(result, "Echo: Hello!");
    }

    #[tokio::test]
    async fn a_locked_phones_single_turn_tells_the_model_the_phone_is_locked() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("s".to_string()).await.unwrap();

        let service = ChatService::new(agent.clone(), "s".to_string(), storage)
            .with_profile_scope(ProfileScope::Guest)
            .with_device_locked(true);
        service
            .chat_once("What's on today?".to_string())
            .await
            .unwrap();

        let sent = agent.last_request().expect("the turn reached the agent");
        assert!(sent.device_locked);
        assert_eq!(sent.profile_scope, ProfileScope::Guest);
    }

    // ── activity events (Agent / Inference / Tool) ───────────────────────

    use crate::security::domain::event::EventCategory;
    use crate::security::mocks::mock_event_log::MockEventLog;

    /// A tool_result JSON string in the shape the chat handler builds.
    fn tool_result(tool: &str) -> String {
        serde_json::json!({ "tool_call_id": "id", "tool": tool, "content": "ok" }).to_string()
    }

    #[test]
    fn bare_tool_name_strips_the_mcp_prefix() {
        assert_eq!(
            bare_tool_name("giap-weather__get_current_weather"),
            "get_current_weather"
        );
        assert_eq!(bare_tool_name("ext-filesystem__read_file"), "read_file");
        // No prefix — unchanged.
        assert_eq!(bare_tool_name("save_memory"), "save_memory");
        // Degenerate: trailing separator, keep the original rather than empty.
        assert_eq!(bare_tool_name("weird__"), "weird__");
    }

    async fn service_with_log(session: &str) -> (ChatService, Arc<MockEventLog>) {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session(session.to_string()).await.unwrap();
        let log = Arc::new(MockEventLog::default());
        let service = ChatService::new(Arc::new(MockAgent::new()), session.to_string(), storage)
            .with_event_log(log.clone());
        (service, log)
    }

    #[tokio::test]
    async fn turn_emits_agent_inference_and_one_tool_event_each() {
        let (service, log) = service_with_log("sess-a").await;

        service
            .persist_assistant_turn(
                // Prefixed ids, as streamed; events record the bare names.
                vec![
                    tool_result("giap-weather__get_current_weather"),
                    tool_result("giap-memory__save_memory"),
                ],
                "here you go",
                Some((120, 34)),
                Some("gemma-4-E2B-it-Q4_K_M"),
            )
            .await
            .unwrap();

        let events = log.all();
        let by_cat = |c: EventCategory| events.iter().filter(|e| e.category == c).count();
        assert_eq!(by_cat(EventCategory::Agent), 1);
        assert_eq!(by_cat(EventCategory::Inference), 1);
        assert_eq!(by_cat(EventCategory::Tool), 2);

        assert!(events
            .iter()
            .all(|e| e.privacy_sensitivity == PrivacySensitivity::Internal
                && e.session_id.as_deref() == Some("sess-a")));

        let agent = events
            .iter()
            .find(|e| e.category == EventCategory::Agent)
            .unwrap();
        assert_eq!(agent.action, "agent.turn");
        assert_eq!(agent.attributes.get("tool_count"), Some(&2_i64.into()));

        let inference = events
            .iter()
            .find(|e| e.category == EventCategory::Inference)
            .unwrap();
        assert_eq!(
            inference.attributes.get("prompt_tokens"),
            Some(&120_i64.into())
        );
        assert_eq!(
            inference.attributes.get("completion_tokens"),
            Some(&34_i64.into())
        );
        assert_eq!(
            inference.attributes.get("model"),
            Some(&"gemma-4-E2B-it-Q4_K_M".into())
        );

        let tools: Vec<_> = events
            .iter()
            .filter(|e| e.category == EventCategory::Tool)
            .filter_map(|e| e.attributes.get("tool").cloned())
            .collect();
        assert!(tools.contains(&"get_current_weather".into()));
        assert!(tools.contains(&"save_memory".into()));
    }

    /// The `agent_chat_stream` path reports no token usage.
    #[tokio::test]
    async fn turn_without_usage_emits_no_inference_event() {
        let (service, log) = service_with_log("sess-b").await;

        service
            .persist_assistant_turn(vec![], "hi", None, None)
            .await
            .unwrap();

        let events = log.all();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.category == EventCategory::Agent)
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.category == EventCategory::Inference)
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn turn_without_event_log_records_nothing_and_succeeds() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("sess-c".to_string()).await.unwrap();
        let service = ChatService::new(Arc::new(MockAgent::new()), "sess-c".to_string(), storage);

        service
            .persist_assistant_turn(vec![tool_result("noop")], "ok", Some((1, 1)), None)
            .await
            .expect("persistence must not fail without an event log");
    }

    #[tokio::test]
    async fn a_transient_tool_result_is_stored_as_its_stub() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("sess-t".to_string()).await.unwrap();
        let service = ChatService::new(
            Arc::new(MockAgent::new()),
            "sess-t".to_string(),
            storage.clone(),
        );
        let stub = "Web search results are not kept after the turn. Sources: kws.go.ke.";
        let searched = serde_json::json!({
            "tool_call_id": "call-1",
            "tool": "giap-knowledge__search_web",
            "content": "Web results for: when does the park close\nNairobi National Park closes at 6:00 PM.",
            "arguments": "{\"question\":\"when does the park close\"}",
            "keep": stub,
        })
        .to_string();
        service
            .persist_assistant_turn(
                vec![searched, tool_result("giap-weather__get_current_weather")],
                "It closes at 6 pm.",
                None,
                None,
            )
            .await
            .unwrap();

        let messages = storage.get_messages("sess-t").await.unwrap();
        let rows: Vec<serde_json::Value> = messages
            .iter()
            .filter(|m| m.message.role == crate::models::domain::message::Role::Tool)
            .map(|m| serde_json::from_str(&m.message.content).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["content"], stub);
        assert_eq!(rows[0]["transient"], true);
        assert!(rows[0].get("keep").is_none(), "{}", rows[0]);
        assert_eq!(rows[0]["tool_call_id"], "call-1");
        assert_eq!(
            rows[0]["arguments"],
            "{\"question\":\"when does the park close\"}"
        );
        let stored: String = messages.iter().map(|m| m.message.content.clone()).collect();
        assert!(!stored.contains("6:00 PM"), "{stored}");
        assert_eq!(
            rows[1]["content"], "ok",
            "a result with no stub is kept whole"
        );
        assert!(rows[1].get("transient").is_none());
    }

    #[test]
    fn a_row_without_a_usable_stub_is_kept_as_it_was() {
        for row in [
            serde_json::json!({"content": "x"}),
            serde_json::json!({"content": "x", "keep": "  "}),
            serde_json::json!({"content": "x", "keep": 3}),
        ] {
            assert_eq!(kept_tool_row(&row), None, "{row}");
        }
    }

    // ── truncate_tool_result (NDJSON 2000-char cap) ──────────────────────

    #[test]
    fn truncate_tool_result_leaves_sub_cap_payload_unchanged() {
        let s = "small result".to_string();
        assert_eq!(truncate_tool_result(s), "small result");
    }

    #[test]
    fn truncate_tool_result_returns_exactly_cap_chars_unchanged() {
        let s = "x".repeat(TOOL_RESULT_MAX_CHARS);
        let out = truncate_tool_result(s.clone());
        assert_eq!(out.chars().count(), TOOL_RESULT_MAX_CHARS);
        assert_eq!(out, s);
    }

    #[test]
    fn truncate_tool_result_caps_oversized_payload_at_char_boundary() {
        let s = "y".repeat(TOOL_RESULT_MAX_CHARS + 500);
        let out = truncate_tool_result(s);
        assert_eq!(out.chars().count(), TOOL_RESULT_MAX_CHARS);
    }

    #[test]
    fn truncate_tool_result_cuts_on_utf8_boundary_not_mid_codepoint() {
        // "é" is 2 bytes: a naive byte cut could split one.
        let s = "é".repeat(TOOL_RESULT_MAX_CHARS + 10);
        let out = truncate_tool_result(s);
        assert_eq!(out.chars().count(), TOOL_RESULT_MAX_CHARS);
        // Still valid UTF-8 (would panic on a mid-codepoint truncate).
        assert!(out.chars().all(|c| c == 'é'));
    }

    // ── derive_title_from_text / ensure_session_title ────────────────────

    #[test]
    fn derive_title_takes_first_six_words() {
        let title = derive_title_from_text("What is the capital of France exactly?");
        assert_eq!(title, "What is the capital of France");
    }

    #[test]
    fn derive_title_trims_quotes_and_whitespace() {
        assert_eq!(derive_title_from_text("  \"hello world\"  "), "hello world");
        assert_eq!(derive_title_from_text("'single quoted'"), "single quoted");
    }

    #[test]
    fn derive_title_empty_for_blank_input() {
        assert_eq!(derive_title_from_text(""), "");
        assert_eq!(derive_title_from_text("   "), "");
    }

    #[test]
    fn derive_title_caps_long_single_word() {
        let long = "a".repeat(100);
        let title = derive_title_from_text(&long);
        // 60 chars + ellipsis
        assert!(title.chars().count() <= 61);
        assert!(title.ends_with('…'));
    }

    #[tokio::test]
    async fn persist_assistant_turn_sets_deterministic_title() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        service
            .persist_user_message("How do I reset my password on the router?")
            .await
            .unwrap();
        service
            .persist_assistant_turn(vec![], "Here's how...", None, None)
            .await
            .unwrap();

        let session = storage.get_session(&session_id).await.unwrap();
        assert_eq!(session.title.as_deref(), Some("How do I reset my password"));
    }

    #[tokio::test]
    async fn persist_assistant_turn_preserves_existing_title() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "kept-title".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        storage
            .update_title(&session_id, "My custom title".to_string())
            .await
            .unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        service.persist_user_message("hello there").await.unwrap();
        service
            .persist_assistant_turn(vec![], "hi", None, None)
            .await
            .unwrap();

        let session = storage.get_session(&session_id).await.unwrap();
        assert_eq!(session.title.as_deref(), Some("My custom title"));
    }

    #[tokio::test]
    async fn a_members_saved_turn_is_handed_to_whoever_waits_for_their_next_one() {
        use crate::user_data::services::condition_events;
        use crate::user_data::services::intentions::ConditionEvent;

        let mut heard = condition_events::listen();
        let storage = Arc::new(InMemorySessionStorage::new());
        let service = |session: &str, scope: ProfileScope| {
            ChatService::new(
                Arc::new(MockAgent::new()),
                session.to_string(),
                storage.clone(),
            )
            .with_profile_scope(scope)
        };
        for (session, scope) in [
            ("turn-household", ProfileScope::Household),
            ("turn-guest", ProfileScope::Guest),
            (
                "turn-member",
                ProfileScope::Owner("turn-test-member".into()),
            ),
        ] {
            storage.create_session(session.to_string()).await.unwrap();
            service(session, scope)
                .persist_user_message("hello there")
                .await
                .unwrap();
        }
        // Other tests raise turns of their own: only this test's member is looked for.
        let mine = loop {
            match heard.recv().await {
                Ok(ConditionEvent::Chat { profile_id }) if profile_id.starts_with("turn-") => {
                    break profile_id
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => panic!("nothing raised"),
                _ => continue,
            }
        };
        assert_eq!(mine, "turn-test-member");
    }

    // ── is_dismissal_or_exit_phrase / classify_voice_command ─────────────

    #[test]
    fn dismissal_phrases_are_detected() {
        assert_eq!(classify_voice_command("goodbye"), VoiceCommand::Dismissal);
        assert_eq!(classify_voice_command("Stop."), VoiceCommand::Dismissal);
        assert_eq!(
            classify_voice_command("  STOP LISTENING  "),
            VoiceCommand::Dismissal
        );
        assert!(is_dismissal_or_exit_phrase("goodbye"));
        assert!(is_dismissal_or_exit_phrase("Stop."));
    }

    #[test]
    fn exit_phrases_are_classified_as_exit() {
        assert_eq!(classify_voice_command("exit"), VoiceCommand::Exit);
        assert_eq!(classify_voice_command("quit!"), VoiceCommand::Exit);
        assert!(is_dismissal_or_exit_phrase("exit"));
        assert!(is_dismissal_or_exit_phrase("quit!"));
    }

    #[test]
    fn non_dismissal_text_is_not_flagged() {
        assert_eq!(
            classify_voice_command("what's the weather like"),
            VoiceCommand::Normal
        );
        assert_eq!(
            classify_voice_command("stop and think about this"),
            VoiceCommand::Normal
        );
        assert_eq!(classify_voice_command(""), VoiceCommand::Normal);
        assert!(!is_dismissal_or_exit_phrase("what's the weather like"));
        assert!(!is_dismissal_or_exit_phrase("stop and think about this"));
        assert!(!is_dismissal_or_exit_phrase(""));
    }

    // ── listen_with_speculative_chat ─────────────────────────────────────

    /// Fires scripted signals, pausing so `select!` can react, then returns `final_transcript`.
    struct ScriptedSpeculativeVoiceInput {
        signals: Vec<SpeculativeSignal>,
        final_transcript: Option<String>,
    }

    #[async_trait::async_trait]
    impl VoiceInput for ScriptedSpeculativeVoiceInput {
        async fn listen(&self) -> Result<Option<String>> {
            Ok(self.final_transcript.clone())
        }

        async fn listen_with_speculative(
            &self,
            on_speculative: Box<dyn Fn(SpeculativeSignal) + Send + Sync>,
        ) -> Result<Option<String>> {
            for sig in &self.signals {
                on_speculative(sig.clone());
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            }
            Ok(self.final_transcript.clone())
        }

        fn prompt(&self) -> &str {
            "> "
        }
    }

    #[tokio::test]
    async fn speculative_chat_runs_and_is_reused_when_confirmed() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let voice_input = Arc::new(ScriptedSpeculativeVoiceInput {
            signals: vec![SpeculativeSignal::Ready("hello".to_string())],
            final_transcript: Some("hello".to_string()),
        });

        let service = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(voice_input);

        let (transcript, speculative) = service.listen_with_speculative_chat().await.unwrap();
        assert_eq!(transcript, Some("hello".to_string()));

        let (spec_transcript, reply) = speculative
            .expect("confirmed, non-dismissal transcript must yield a speculative handle");
        assert_eq!(
            spec_transcript, "hello",
            "the handle must carry the provisional transcript for the confirm-vs-spec gate"
        );
        let response = reply.handle.await.unwrap().unwrap();
        assert_eq!(response.text, "Echo: hello");

        let msgs = storage.get_messages(&session_id).await.unwrap();
        assert!(
            msgs.is_empty(),
            "speculative stream must not persist; found {} messages",
            msgs.len()
        );
    }

    #[tokio::test]
    async fn speculative_chat_invalidated_on_resumed_speech_yields_no_handle() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let voice_input = Arc::new(ScriptedSpeculativeVoiceInput {
            signals: vec![
                SpeculativeSignal::Ready("hello".to_string()),
                SpeculativeSignal::Invalidated,
            ],
            final_transcript: Some("hello there".to_string()),
        });

        let service = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(voice_input);

        let (transcript, speculative) = service.listen_with_speculative_chat().await.unwrap();
        assert_eq!(transcript, Some("hello there".to_string()));
        assert!(
            speculative.is_none(),
            "a false pause must abort the speculative job, not hand it back"
        );
    }

    #[tokio::test]
    async fn speculative_chat_skips_dismissal_phrases() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let voice_input = Arc::new(ScriptedSpeculativeVoiceInput {
            signals: vec![SpeculativeSignal::Ready("goodbye".to_string())],
            final_transcript: Some("goodbye".to_string()),
        });

        let service = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(voice_input);

        let (transcript, speculative) = service.listen_with_speculative_chat().await.unwrap();
        assert_eq!(transcript, Some("goodbye".to_string()));
        assert!(
            speculative.is_none(),
            "dismissal phrases must never get a speculative chat call"
        );
    }

    // ── Phantom-turn persistence invariant (data integrity) ──────────────

    #[tokio::test]
    async fn confirmed_turn_persists_exactly_once_user_and_assistant() {
        // The ground truth the speculative path must match.
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        service
            .chat_stream_once("what's the weather".to_string())
            .await
            .unwrap();

        let msgs = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "exactly one user + one assistant message must persist per turn"
        );
    }

    #[tokio::test]
    async fn stream_response_inner_persists_nothing() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        let response = service
            .stream_response_inner("hello".to_string(), std::time::Instant::now())
            .await
            .unwrap();
        assert_eq!(response.text, "Echo: hello");

        let msgs = storage.get_messages(&session_id).await.unwrap();
        assert!(
            msgs.is_empty(),
            "stream_response_inner must not persist; found {} messages",
            msgs.len()
        );
    }

    /// Counts the turns begun and ended.
    #[derive(Default)]
    struct CountingTurns {
        begun: std::sync::atomic::AtomicUsize,
        ended: std::sync::atomic::AtomicUsize,
    }

    impl CountingTurns {
        fn counts(&self) -> (usize, usize) {
            use std::sync::atomic::Ordering::SeqCst;
            (self.begun.load(SeqCst), self.ended.load(SeqCst))
        }
    }

    #[async_trait::async_trait]
    impl VoiceOutput for CountingTurns {
        async fn speak(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn begin_utterance(&self) {
            self.begun.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn end_utterance(&self) {
            self.ended.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// An engine that goes away half a sentence into its reply.
    struct EngineGoesAway;

    #[async_trait::async_trait]
    impl crate::models::ports::agent::Agent for EngineGoesAway {
        async fn chat(
            &self,
            _request: crate::models::ports::agent::AgentRequest,
        ) -> Result<crate::models::ports::agent::AgentResponse> {
            anyhow::bail!("the engine went away")
        }
        async fn chat_stream(
            &self,
            _request: crate::models::ports::agent::AgentRequest,
        ) -> Result<
            futures::stream::BoxStream<
                'static,
                Result<crate::models::ports::agent::AgentStreamEvent>,
            >,
        > {
            use futures::StreamExt;
            let stream = async_stream::stream! {
                yield Ok(crate::models::ports::agent::AgentStreamEvent::Text {
                    content: "Half a sen".to_string(),
                });
                yield Err(anyhow::anyhow!("the engine went away"));
            };
            Ok(stream.boxed())
        }
    }

    /// A turn holds the audio bus, and other audio stays paused, until it ends, so a turn that
    /// fails partway must still end, or the speaker and the music never come back.
    #[tokio::test]
    async fn every_turn_begun_is_ended_even_one_that_fails() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("turns".to_string()).await.unwrap();
        let out = Arc::new(CountingTurns::default());

        let service = ChatService::new(Arc::new(MockAgent::new()), "turns".into(), storage.clone())
            .with_voice_output(out.clone());
        service
            .stream_response_inner("hello".to_string(), std::time::Instant::now())
            .await
            .unwrap();
        assert_eq!(out.counts(), (1, 1));

        let failing = ChatService::new(Arc::new(EngineGoesAway), "turns".into(), storage)
            .with_voice_output(out.clone());
        let outcome = failing
            .stream_response_inner("hello".to_string(), std::time::Instant::now())
            .await;
        assert!(outcome.is_err());
        assert_eq!(out.counts(), (2, 2), "a failed turn was never ended");
    }

    #[tokio::test]
    async fn persist_confirmed_turn_writes_confirmed_transcript_only() {
        // Simulates the run_loop gate after a mismatched provisional transcript.
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());

        // Provisional stream (no persistence).
        let response = service
            .stream_response_inner("weath".to_string(), std::time::Instant::now())
            .await
            .unwrap();

        // Confirmed transcript differs — commit the CONFIRMED one.
        let mut request = service.keep_request("what's the weather", None).await;
        service
            .persist_confirmed_turn(&mut request, &response.text, response.usage.as_ref(), &[])
            .await
            .unwrap();

        let msgs = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(msgs.len(), 2, "exactly one user + one assistant turn");
        assert_eq!(
            msgs[0].message.content, "what's the weather",
            "the persisted user turn must be the CONFIRMED transcript, never the provisional one"
        );
    }

    #[tokio::test]
    async fn chat_stream_once_sets_voice_mode_true() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent.clone(), session_id.clone(), storage.clone());
        service
            .chat_stream_once("Hello!".to_string())
            .await
            .unwrap();

        let request = agent.last_request().expect("agent should have been called");
        assert!(
            request.voice_mode,
            "chat_stream_once must set voice_mode: true so the agent renders \
             the <voice-mode> prompt section"
        );
    }

    #[tokio::test]
    async fn chat_persists_messages_to_storage() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        service
            .chat_once("First message".to_string())
            .await
            .unwrap();

        let messages = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(messages.len(), 2); // User message + Assistant response
        assert_eq!(messages[0].message.content, "First message");
        assert!(messages[1].message.content.contains("First message"));
    }

    #[tokio::test]
    async fn chat_messages_persist_across_iterations() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());

        service.chat_once("Message 1".to_string()).await.unwrap();

        service.chat_once("Message 2".to_string()).await.unwrap();

        let messages = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(messages.len(), 4); // 2 iterations × 2 messages each
        assert_eq!(messages[0].message.content, "Message 1");
        assert_eq!(messages[2].message.content, "Message 2");
    }

    #[tokio::test]
    async fn chat_with_provider_auto_generates_title() {
        let agent = Arc::new(MockAgent::new());
        let provider = Arc::new(MockProvider::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-test".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service =
            ChatService::new(agent, session_id.clone(), storage.clone()).with_provider(provider);

        service
            .chat_once("What is the weather?".to_string())
            .await
            .unwrap();

        let session = storage.get_session(&session_id).await.unwrap();
        // MockProvider returns "Mock response to: ..." which becomes the title
        assert!(
            session.title.is_some(),
            "Title should be auto-generated after first exchange"
        );
        let title = session.title.unwrap();
        assert!(!title.is_empty(), "Title should not be empty");
    }

    #[tokio::test]
    async fn title_not_regenerated_on_second_message() {
        let agent = Arc::new(MockAgent::new());
        let provider = Arc::new(MockProvider::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-stable".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service =
            ChatService::new(agent, session_id.clone(), storage.clone()).with_provider(provider);

        service.chat_once("Hello".to_string()).await.unwrap();
        let first_title = storage
            .get_session(&session_id)
            .await
            .unwrap()
            .title
            .clone();

        service.chat_once("How are you?".to_string()).await.unwrap();
        let second_title = storage
            .get_session(&session_id)
            .await
            .unwrap()
            .title
            .clone();

        assert_eq!(
            first_title, second_title,
            "Title should not change after first generation"
        );
    }

    /// A `user`-marked title would be frozen: the idle pass never touches what a person named.
    #[tokio::test]
    async fn a_first_exchange_title_is_recorded_as_the_models_guess() {
        let agent = Arc::new(MockAgent::new());
        let provider = Arc::new(MockProvider::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-provenance".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service =
            ChatService::new(agent, session_id.clone(), storage.clone()).with_provider(provider);
        service.chat_once("Hello".to_string()).await.unwrap();

        let (source, through) = storage.get_title_provenance(&session_id).await.unwrap();
        assert_eq!(
            source.as_deref(),
            Some("model"),
            "a title the model wrote must not masquerade as one a person typed"
        );
        assert!(
            through.is_some(),
            "the reach must be recorded, or the idle pass cannot tell when the \
             conversation has outgrown this name"
        );
    }

    #[tokio::test]
    async fn a_first_exchange_title_obeys_the_shared_ten_word_ceiling() {
        use crate::shared::services::session_title::MAX_TITLE_WORDS;

        let agent = Arc::new(MockAgent::new());
        let provider = Arc::new(MockProvider::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-ceiling".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service =
            ChatService::new(agent, session_id.clone(), storage.clone()).with_provider(provider);
        service.chat_once("Hello".to_string()).await.unwrap();

        if let Some(title) = storage.get_session(&session_id).await.unwrap().title {
            assert!(
                title.split_whitespace().count() <= MAX_TITLE_WORDS,
                "stored title {title:?} exceeds the ceiling"
            );
        }
    }

    #[tokio::test]
    async fn no_title_without_provider() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "no-provider".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let service = ChatService::new(agent, session_id.clone(), storage.clone());
        service.chat_once("Hello".to_string()).await.unwrap();

        let session = storage.get_session(&session_id).await.unwrap();
        assert!(
            session.title.is_none(),
            "No title should be set without a provider"
        );
    }

    #[tokio::test]
    async fn with_voice_input_builder_compiles() {
        use crate::shared::services::stdin_input::StdinInput;
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let _service = ChatService::new(agent, session_id, storage)
            .with_voice_input(Arc::new(StdinInput::new()));
    }

    #[tokio::test]
    async fn with_voice_output_builder_compiles() {
        use crate::shared::services::print_output::PrintOutput;
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "test-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let _service =
            ChatService::new(agent, session_id, storage).with_voice_output(Arc::new(PrintOutput));
    }

    // ── InstantActivation race fix + event sink (terminal-voice-in-desktop) ──
    //
    // pond-server is check-only in CI, so this `run_loop` coverage lives here.

    /// Plays scripted utterances, then `None` (EOF) so `run_loop` exits cleanly.
    struct ScriptedListenInput {
        script: std::sync::Mutex<std::collections::VecDeque<Option<String>>>,
    }

    impl ScriptedListenInput {
        fn new(lines: impl IntoIterator<Item = &'static str>) -> Self {
            let mut deque: std::collections::VecDeque<Option<String>> =
                lines.into_iter().map(|s| Some(s.to_string())).collect();
            deque.push_back(None);
            Self {
                script: std::sync::Mutex::new(deque),
            }
        }
    }

    #[async_trait::async_trait]
    impl VoiceInput for ScriptedListenInput {
        async fn listen(&self) -> Result<Option<String>> {
            Ok(self.script.lock().unwrap().pop_front().flatten())
        }
    }

    /// Captures every string passed to `speak()`.
    #[derive(Default)]
    struct CapturingSpeak {
        spoken: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl VoiceOutput for CapturingSpeak {
        async fn speak(&self, text: &str) -> Result<()> {
            self.spoken.lock().unwrap().push(text.to_string());
            Ok(())
        }
    }

    /// Counts thinking-tone starts and stops. `speak` is irrelevant here.
    #[derive(Default)]
    struct CountingTone {
        starts: std::sync::atomic::AtomicUsize,
        stops: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl VoiceOutput for CountingTone {
        async fn speak(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn start_thinking_tone(&self) {
            self.starts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn stop_thinking_tone(&self) {
            self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl CountingTone {
        fn counts(&self) -> (usize, usize) {
            (
                self.starts.load(std::sync::atomic::Ordering::SeqCst),
                self.stops.load(std::sync::atomic::Ordering::SeqCst),
            )
        }
    }

    /// Start-then-stop is not "off": it is an audible click.
    #[test]
    fn a_disabled_tone_never_starts() {
        let out = Arc::new(CountingTone::default());
        {
            let _tone = WorkingTone::start(out.clone(), false);
        }
        assert_eq!(
            out.counts().0,
            0,
            "the tone started despite the setting being off"
        );
    }

    /// Asserts counts, not "no panic": the failure this guards is a silent no-op.
    #[test]
    fn an_enabled_tone_starts_once_and_stops_once() {
        let out = Arc::new(CountingTone::default());
        {
            let mut tone = WorkingTone::start(out.clone(), true);
            assert_eq!(out.counts(), (1, 0), "tone did not start when enabled");
            // stop() runs more than once in practice (several paths to the first sentence).
            tone.stop();
            tone.stop();
            assert_eq!(out.counts(), (1, 1), "stop() is not idempotent");
        }
        assert_eq!(
            out.counts(),
            (1, 1),
            "Drop stopped an already-stopped tone a second time"
        );
    }

    /// Covers the `?`-on-stream-error path, which never calls `stop()`.
    #[test]
    fn dropping_the_guard_stops_a_running_tone() {
        let out = Arc::new(CountingTone::default());
        {
            let _tone = WorkingTone::start(out.clone(), true);
        }
        assert_eq!(
            out.counts(),
            (1, 1),
            "an early return left the tone playing for the life of the process"
        );
    }

    /// A thread-safe collector for the event sink.
    #[derive(Clone, Default)]
    struct EventCollector {
        events: Arc<std::sync::Mutex<Vec<WorkflowEvent>>>,
    }

    impl EventCollector {
        fn sink(&self) -> WorkflowEventSink {
            let events = self.events.clone();
            Arc::new(move |ev: &WorkflowEvent| {
                events.lock().unwrap().push(ev.clone());
            })
        }

        fn ndjson_events(&self) -> Vec<WorkflowEvent> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.to_ndjson().is_some())
                .cloned()
                .collect()
        }
    }

    /// Storage whose `add_message` always fails (a simulated SQLITE_BUSY); the rest delegates.
    struct FailingAddStorage {
        inner: InMemorySessionStorage,
        /// Stores the first message and then fails, as SQLite does when only its second write is
        /// refused; the rest succeed.
        fails_once_after_storing: Option<std::sync::atomic::AtomicBool>,
    }

    impl FailingAddStorage {
        fn new() -> Self {
            Self {
                inner: InMemorySessionStorage::new(),
                fails_once_after_storing: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::user_data::ports::session_storage::SessionStorage for FailingAddStorage {
        async fn create_session(
            &self,
            session_id: String,
        ) -> std::result::Result<
            crate::user_data::domain::session::Session,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.create_session(session_id).await
        }
        async fn get_session(
            &self,
            session_id: &str,
        ) -> std::result::Result<
            crate::user_data::domain::session::Session,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.get_session(session_id).await
        }
        async fn add_message(
            &self,
            session_id: String,
            message: crate::user_data::domain::session::SessionMessage,
        ) -> std::result::Result<
            crate::user_data::domain::session::SessionMessage,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            if let Some(failed) = &self.fails_once_after_storing {
                let stored = self.inner.add_message(session_id, message).await?;
                if failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return Ok(stored);
                }
            }
            Err(
                crate::user_data::ports::session_storage::SessionStorageError::StorageError(
                    "simulated SQLITE_BUSY".to_string(),
                ),
            )
        }
        async fn get_messages(
            &self,
            session_id: &str,
        ) -> std::result::Result<
            Vec<crate::user_data::domain::session::SessionMessage>,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.get_messages(session_id).await
        }
        async fn update_title(
            &self,
            session_id: &str,
            title: String,
        ) -> std::result::Result<(), crate::user_data::ports::session_storage::SessionStorageError>
        {
            self.inner.update_title(session_id, title).await
        }
        async fn delete_session(
            &self,
            session_id: &str,
        ) -> std::result::Result<(), crate::user_data::ports::session_storage::SessionStorageError>
        {
            self.inner.delete_session(session_id).await
        }
        async fn list_sessions(
            &self,
        ) -> std::result::Result<
            Vec<crate::user_data::domain::session::Session>,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.list_sessions().await
        }
        async fn get_messages_paginated(
            &self,
            session_id: &str,
            limit: usize,
            offset: usize,
        ) -> std::result::Result<
            Vec<crate::user_data::domain::session::SessionMessage>,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner
                .get_messages_paginated(session_id, limit, offset)
                .await
        }
        async fn get_recent_messages(
            &self,
            session_id: &str,
            limit: usize,
        ) -> std::result::Result<
            Vec<crate::user_data::domain::session::SessionMessage>,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.get_recent_messages(session_id, limit).await
        }
        async fn count_messages(
            &self,
            session_id: &str,
        ) -> std::result::Result<u64, crate::user_data::ports::session_storage::SessionStorageError>
        {
            self.inner.count_messages(session_id).await
        }
        async fn first_user_message(
            &self,
            session_id: &str,
        ) -> std::result::Result<
            Option<String>,
            crate::user_data::ports::session_storage::SessionStorageError,
        > {
            self.inner.first_user_message(session_id).await
        }
    }

    #[tokio::test]
    async fn a_microphone_that_fails_then_recovers_does_not_end_the_session() {
        use async_trait::async_trait;
        use std::sync::atomic::{AtomicU32, Ordering};

        /// Fails `fail_times` times, then activates.
        struct FlakyMic {
            attempts: AtomicU32,
            fail_times: u32,
        }

        #[async_trait]
        impl StreamingWakeWordDetector for FlakyMic {
            async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
                if self.attempts.fetch_add(1, Ordering::SeqCst) < self.fail_times {
                    return Err(anyhow::anyhow!(
                        "The requested stream configuration is not supported by the device."
                    ));
                }
                Ok(WakeWordActivation {
                    captured_audio: None,
                    ..Default::default()
                })
            }
            fn supports_interruption(&self) -> bool {
                false
            }
        }

        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "flaky-mic".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let output = Arc::new(CapturingSpeak::default());
        let svc = ChatService::new(agent, session_id, storage)
            .with_voice_input(Arc::new(ScriptedListenInput::new(["what time is it"])))
            .with_voice_output(output.clone())
            .with_wake_word_detector(Arc::new(FlakyMic {
                attempts: AtomicU32::new(0),
                fail_times: 2,
            }));

        svc.run_loop()
            .await
            .expect("a recoverable device error must not end the loop");

        let spoken = output.spoken.lock().unwrap().clone();
        assert!(
            spoken.iter().any(|s| s.contains("what time is it")),
            "the turn must run once the microphone came back; got: {spoken:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_microphone_that_never_recovers_reports_instead_of_hanging() {
        use async_trait::async_trait;

        struct DeadMic;

        #[async_trait]
        impl StreamingWakeWordDetector for DeadMic {
            async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
                Err(anyhow::anyhow!("no audio input device found"))
            }
            fn supports_interruption(&self) -> bool {
                false
            }
        }

        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "dead-mic".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let svc =
            ChatService::new(agent, session_id, storage).with_wake_word_detector(Arc::new(DeadMic));

        let err = svc
            .run_loop()
            .await
            .expect_err("a permanently absent microphone must surface");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("microphone"),
            "the error must name the microphone: {msg}"
        );
    }

    #[tokio::test]
    async fn run_loop_completes_turn_under_instant_activation() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "instant-race".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let output = Arc::new(CapturingSpeak::default());
        let input = Arc::new(ScriptedListenInput::new(["what is the capital of France"]));

        // Default wake-word detector is InstantActivation (supports_interruption=false).
        let svc = ChatService::new(agent, session_id, storage)
            .with_voice_input(input)
            .with_voice_output(output.clone());

        svc.run_loop().await.unwrap();

        let spoken = output.spoken.lock().unwrap().clone();
        assert!(
            spoken.iter().any(|s| s.contains("what is the capital")),
            "the turn must complete and reach speak(); got: {spoken:?}"
        );
    }

    /// Hears scripted lines and hands over one recording, as the ear does after a request.
    struct HeardInput {
        lines: ScriptedListenInput,
        wav: std::sync::Mutex<Option<Vec<u8>>>,
    }

    #[async_trait::async_trait]
    impl VoiceInput for HeardInput {
        async fn listen(&self) -> Result<Option<String>> {
            self.lines.listen().await
        }

        fn take_heard_audio(&self) -> Option<HeardAudio> {
            let wav = self.wav.lock().unwrap().take()?;
            Some(HeardAudio {
                wav,
                voiced_ms: None,
            })
        }
    }

    /// Whether the model hears.
    struct Hears(bool);

    #[async_trait::async_trait]
    impl ModelHears for Hears {
        async fn model_hears(&self) -> bool {
            self.0
        }
    }

    /// Hears one unworded recording for each length of speech scripted, then nothing more.
    struct Unworded(std::sync::Mutex<std::collections::VecDeque<u32>>, bool);

    impl Unworded {
        /// Each recording is kept, as the ear does.
        fn recorded(voiced_ms: &[u32]) -> Arc<Self> {
            Arc::new(Self(
                std::sync::Mutex::new(voiced_ms.iter().copied().collect()),
                true,
            ))
        }

        fn lost(voiced_ms: &[u32]) -> Arc<Self> {
            Arc::new(Self(
                std::sync::Mutex::new(voiced_ms.iter().copied().collect()),
                false,
            ))
        }
    }

    #[async_trait::async_trait]
    impl VoiceInput for Unworded {
        async fn listen(&self) -> Result<Option<String>> {
            let more = !self.0.lock().unwrap().is_empty();
            Ok(more.then(|| UNWORDED_SPEECH.to_string()))
        }

        fn take_heard_audio(&self) -> Option<HeardAudio> {
            let voiced_ms = self.0.lock().unwrap().pop_front()?;
            self.1.then(|| HeardAudio {
                wav: b"RIFF".to_vec(),
                voiced_ms: Some(voiced_ms),
            })
        }
    }

    use crate::user_data::domain::message_note::{Heard, HeardBy};

    /// Answers every turn with a question, as a model does that could not make a recording out.
    #[derive(Default)]
    struct AsksAgain {
        requests: std::sync::Mutex<Vec<AgentRequest>>,
        uses_a_tool: bool,
        /// The words its model was given in place of every recording.
        heard: Option<Heard>,
    }

    fn heard(text: &str) -> Heard {
        Heard {
            text: text.to_string(),
            by: HeardBy::Whisper,
        }
    }

    const SAY_IT_AGAIN: &str = "I could not make out that voice note. Could you say it again?";

    #[async_trait::async_trait]
    impl Agent for AsksAgain {
        async fn chat(
            &self,
            _request: AgentRequest,
        ) -> Result<crate::shared::domain::agent::AgentResponse> {
            unreachable!("the voice loop streams")
        }

        async fn chat_stream(
            &self,
            request: AgentRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<AgentStreamEvent>>> {
            let done = AgentStreamEvent::Done {
                session_id: request.session_id.clone(),
                model_role: request.model_role.clone(),
                usage: None,
                stats: None,
            };
            self.requests.lock().unwrap().push(request);
            let mut events = Vec::new();
            if self.uses_a_tool {
                events.push(AgentStreamEvent::ToolCall {
                    id: "1".to_string(),
                    tool: "giap-devices__turn_off".to_string(),
                    input: None,
                });
            }
            events.push(AgentStreamEvent::Text {
                content: SAY_IT_AGAIN.to_string(),
            });
            events.push(done);
            Ok(futures::stream::iter(events.into_iter().map(Ok)).boxed())
        }

        fn words_used_for(&self, _recording: &AudioAttachment) -> Option<Heard> {
            self.heard.clone()
        }
    }

    /// One wordless room request to an agent whose model was given `heard` in its place: the row
    /// saved for it, and what the shell was told after its transcript.
    async fn room_request_worded_as(heard: Option<Heard>) -> (SessionMessage, Vec<WorkflowEvent>) {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage
            .create_session("unworded".to_string())
            .await
            .unwrap();
        let collector = EventCollector::default();
        let agent = Arc::new(AsksAgain {
            heard,
            ..Default::default()
        });
        let svc = ChatService::new(agent, "unworded".to_string(), storage.clone())
            .with_voice_input(Unworded::recorded(&[3000]))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_model_hearing(Arc::new(Hears(true)))
            .with_event_sink(collector.sink());
        run_bounded(&svc).await.unwrap();

        let asked = storage.get_messages("unworded").await.unwrap()[0].clone();
        assert_eq!(asked.message.content, UNWORDED_SPEECH);
        let events = collector.events.lock().unwrap().clone();
        let told = events
            .into_iter()
            .skip_while(|e| !matches!(e, WorkflowEvent::Transcript { .. }))
            .collect();
        (asked, told)
    }

    #[tokio::test]
    async fn words_the_model_was_given_for_a_room_request_are_kept_and_told_before_it_ends() {
        let words = heard("how far is Naivasha");
        let (asked, told) = room_request_worded_as(Some(words.clone())).await;
        assert_eq!(asked.note.unwrap().heard, Some(words));
        let at = |wanted: fn(&WorkflowEvent) -> bool| told.iter().position(wanted);
        let heard_at =
            at(|e| matches!(e, WorkflowEvent::Heard { text } if text == "how far is Naivasha"));
        assert!(heard_at.is_some(), "{told:?}");
        assert!(heard_at < at(|e| matches!(e, WorkflowEvent::TurnComplete { .. })));
    }

    #[tokio::test]
    async fn a_room_request_the_model_heard_itself_has_no_words_to_keep_or_tell() {
        let (asked, told) = room_request_worded_as(None).await;
        assert_eq!(asked.note.unwrap().heard, None);
        assert!(!told
            .iter()
            .any(|e| matches!(e, WorkflowEvent::Heard { .. })));
    }

    #[tokio::test]
    async fn a_room_request_cut_short_keeps_the_words_its_model_was_given() {
        for (stopped_by, interrupted) in [(None, true), (Some(StopReason::Shutdown), false)] {
            let storage = Arc::new(InMemorySessionStorage::new());
            storage
                .create_session("unworded".to_string())
                .await
                .unwrap();
            let collector = EventCollector::default();
            let words = heard("how far is Naivasha");
            let agent = Arc::new(AsksAgain {
                heard: Some(words.clone()),
                ..Default::default()
            });
            let svc = ChatService::new(agent, "unworded".to_string(), storage.clone())
                .with_event_sink(collector.sink());
            let recording = AudioAttachment {
                data: "UklGRg==".to_string(),
                mime_type: "audio/wav".to_string(),
                name: None,
                heard_as: None,
            };
            let request = svc.keep_request(UNWORDED_SPEECH, Some(recording)).await;
            svc.keep_cut_turn(request, None, stopped_by).await;

            let rows = storage.get_messages("unworded").await.unwrap();
            let note = rows[0].note.clone().unwrap();
            assert_eq!((rows.len(), note.heard), (1, Some(words)));
            assert_eq!((note.interrupted, note.spoken), (interrupted, true));
            let events = collector.events.lock().unwrap().clone();
            assert!(events.iter().any(
                |e| matches!(e, WorkflowEvent::Heard { text } if text == "how far is Naivasha")
            ));
        }
    }

    #[tokio::test]
    async fn a_sent_notes_words_are_kept_under_it_and_without_words_nothing_is_stored_or_awaited() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage
            .create_session("unworded".to_string())
            .await
            .unwrap();
        let recording = AudioAttachment {
            data: "UklGRg==".to_string(),
            mime_type: "audio/wav".to_string(),
            name: None,
            heard_as: None,
        };
        for words in [Some(heard("tea at four")), None] {
            let agent = Arc::new(AsksAgain {
                heard: words.clone(),
                ..Default::default()
            });
            let svc = ChatService::new(agent.clone(), "unworded".to_string(), storage.clone());
            let id = svc
                .persist_user_message_with_images(UNWORDED_SPEECH, Vec::new())
                .await
                .unwrap();
            // What the route tells the phone to look for: without words, nothing is to come.
            let kept = svc.keep_words_used_for(&recording, &id).await;
            assert_eq!(kept, words.is_some());
            let saved = storage.get_messages("unworded").await.unwrap();
            let row = saved.into_iter().find(|m| m.id == id).unwrap();
            assert_eq!(row.note.and_then(|n| n.heard), words);
            assert!(
                agent.requests.lock().unwrap().is_empty(),
                "the model is never asked for them"
            );
        }
    }

    /// Runs the loop over `input` and marks each wait for the wake word and each turn. A follow-up
    /// that hears nothing more ends on one last wait.
    async fn unworded_marks(
        input: Arc<Unworded>,
        agent: Arc<AsksAgain>,
        hears: bool,
    ) -> (Vec<&'static str>, Vec<SessionMessage>) {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage
            .create_session("unworded".to_string())
            .await
            .unwrap();
        let collector = EventCollector::default();
        let svc = ChatService::new(agent, "unworded".to_string(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_model_hearing(Arc::new(Hears(hears)))
            .with_event_sink(collector.sink());
        run_bounded(&svc).await.unwrap();
        let marks = collector
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::StateChanged {
                    state: WorkflowState::Wait,
                } => Some("wait"),
                WorkflowEvent::Transcript { .. } => Some("turn"),
                _ => None,
            })
            .collect();
        (marks, storage.get_messages("unworded").await.unwrap())
    }

    #[tokio::test]
    async fn the_second_unheard_follow_up_in_a_row_needs_the_wake_word() {
        let (marks, _) = unworded_marks(Unworded::recorded(&[300; 5]), Arc::default(), true).await;
        assert_eq!(
            marks,
            ["wait", "turn", "turn", "wait", "turn", "turn", "wait", "turn", "wait"],
            "one doubtful follow-up is taken; the next needs the wake word"
        );
    }

    /// A television is as long as a person, and the model asks it to say that again every time.
    #[tokio::test]
    async fn long_speech_nothing_comes_of_cannot_keep_the_mic_open_for_ever() {
        let (marks, _) = unworded_marks(Unworded::recorded(&[3000; 6]), Arc::default(), true).await;
        assert_eq!(
            marks,
            ["wait", "turn", "turn", "turn", "turn", "wait", "turn", "turn", "wait"],
            "three follow-ups after the wake, then the wake word"
        );
    }

    #[tokio::test]
    async fn a_conversation_the_model_follows_keeps_its_follow_ups() {
        let long = Unworded::recorded(&[900, 900, 900]);
        let (marks, _) = unworded_marks(long, Arc::default(), true).await;
        assert_eq!(
            marks,
            ["wait", "turn", "turn", "turn", "wait"],
            "clear answers are taken with no wake word between them"
        );

        let acting = Arc::new(AsksAgain {
            uses_a_tool: true,
            ..AsksAgain::default()
        });
        let mixed = Unworded::recorded(&[300, 300, 3000, 3000, 3000, 3000, 300]);
        let (marks, _) = unworded_marks(mixed, acting, true).await;
        assert_eq!(
            marks,
            ["wait", "turn", "turn", "turn", "turn", "turn", "turn", "turn", "wait"],
            "what the model acted on was understood, a short yes too"
        );
    }

    #[tokio::test]
    async fn an_unworded_turn_is_its_recording_to_the_model_and_a_voice_note_in_the_history() {
        let agent = Arc::new(AsksAgain::default());
        let (_, rows) = unworded_marks(Unworded::recorded(&[900, 900]), agent.clone(), true).await;
        for request in agent.requests.lock().unwrap().iter() {
            assert_eq!(request.message, "");
            assert_eq!(request.audio.len(), 1);
            assert_eq!(request.audio[0].heard_as.as_deref(), Some(""));
        }
        let said: Vec<&str> = rows
            .iter()
            .filter(|m| m.message.role == Role::User)
            .map(|m| m.message.content.as_str())
            .collect();
        assert_eq!(said, ["[Voice note]"; 2]);
    }

    #[tokio::test]
    async fn speech_with_neither_words_nor_a_way_to_hear_it_is_no_turn() {
        for (input, hears) in [
            (Unworded::lost(&[900]), true),
            (Unworded::recorded(&[900]), false),
        ] {
            let agent = Arc::new(AsksAgain::default());
            let (marks, rows) = unworded_marks(input, agent.clone(), hears).await;
            assert_eq!(
                marks,
                ["wait", "wait"],
                "back to the wake word, with no turn"
            );
            assert!(agent.requests.lock().unwrap().is_empty());
            assert!(rows.is_empty());
        }
    }

    #[tokio::test]
    async fn a_session_is_titled_by_its_first_words_not_by_a_recording() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("s".to_string()).await.unwrap();
        let svc = ChatService::new(Arc::new(MockAgent::new()), "s".to_string(), storage.clone());
        let title = || async { storage.get_session("s").await.unwrap().title };
        for mark in ["[Voice note]", "[spoken]"] {
            svc.persist_user_message(mark).await.unwrap();
            svc.ensure_session_title().await;
            assert_eq!(title().await, None, "{mark} is no title");
        }
        svc.persist_user_message("water the plants on Friday")
            .await
            .unwrap();
        svc.ensure_session_title().await;
        assert_eq!(title().await.as_deref(), Some("water the plants on Friday"));
    }

    #[tokio::test]
    async fn a_note_sent_with_typed_text_titles_a_session_by_the_text_alone() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("s".to_string()).await.unwrap();
        let svc = ChatService::new(Arc::new(MockAgent::new()), "s".to_string(), storage.clone());
        svc.persist_user_message("About the roof\n[Voice note]")
            .await
            .unwrap();
        svc.ensure_session_title().await;
        let title = storage.get_session("s").await.unwrap().title;
        assert_eq!(title.as_deref(), Some("About the roof"));
    }

    async fn voice_turn_request(hears: Hears, wav: &[u8]) -> AgentRequest {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("heard".to_string()).await.unwrap();
        let input = Arc::new(HeardInput {
            lines: ScriptedListenInput::new(["what time is it"]),
            wav: std::sync::Mutex::new(Some(wav.to_vec())),
        });
        ChatService::new(agent.clone(), "heard".to_string(), storage)
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_model_hearing(Arc::new(hears))
            .run_loop()
            .await
            .unwrap();
        agent.last_request().expect("the turn reached the agent")
    }

    /// The echo check guards a follow-up against the pond hearing itself; a turn the wake word
    /// opened is someone asking, even when the words match the last reply.
    #[tokio::test]
    async fn a_wake_word_turn_is_never_dropped_as_an_echo_of_the_last_reply() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("echo".to_string()).await.unwrap();
        // The reply asks nothing, so the next listen waits for the wake; it hears nothing, and the
        // third is woken again.
        let input = Arc::new(ScriptedListenInput::new(["hello", "", "Echo: hello"]));
        ChatService::new(agent.clone(), "echo".to_string(), storage)
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .run_loop()
            .await
            .unwrap();
        assert_eq!(
            agent.last_request().unwrap().message,
            "Echo: hello",
            "the words of the last reply, asked after the wake word, still reach the model"
        );
    }

    /// The mock replies "Echo: <input>", so an input ending in a question gives a reply that asks.
    #[tokio::test]
    async fn only_a_reply_that_asked_listens_on_without_the_wake_word() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("asked".to_string()).await.unwrap();
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(MockAgent::new()), "asked".to_string(), storage)
            .with_voice_input(Arc::new(ScriptedListenInput::new([
                "shall we go?",
                "yes",
                "hello",
            ])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink());
        run_bounded(&svc).await.unwrap();
        let marks: Vec<String> = collector
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::StateChanged {
                    state: WorkflowState::Wait,
                } => Some("wait".to_string()),
                WorkflowEvent::Transcript { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            marks,
            ["wait", "shall we go?", "yes", "wait", "hello", "wait"],
            "the answer to a question needs no wake; what follows a statement does"
        );
    }

    #[tokio::test]
    async fn a_voice_turn_carries_its_recording_only_to_a_model_that_hears() {
        use base64::Engine as _;
        let wav = b"RIFF\x24\x00\x00\x00WAVE".to_vec();

        let heard = voice_turn_request(Hears(true), &wav).await;
        assert_eq!(heard.message, "", "the model goes by the recording");
        assert_eq!(heard.message_or_heard(), "what time is it");
        assert_eq!(heard.audio.len(), 1);
        assert_eq!(heard.audio[0].heard_as.as_deref(), Some("what time is it"));
        assert_eq!(heard.audio[0].mime_type, "audio/wav");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&heard.audio[0].data)
                .unwrap(),
            wav
        );

        let unheard = voice_turn_request(Hears(false), &wav).await;
        assert_eq!(unheard.message, "what time is it");
        assert!(
            unheard.audio.is_empty(),
            "a model that cannot hear gets the text alone"
        );
    }

    #[tokio::test]
    async fn run_loop_persists_exactly_one_turn_under_instant_activation() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "instant-persist".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let input = Arc::new(ScriptedListenInput::new(["hello there"]));
        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()));

        svc.run_loop().await.unwrap();

        let msgs = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "exactly one user + one assistant message must persist"
        );
    }

    #[tokio::test]
    async fn run_loop_derives_deterministic_session_title_without_provider() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "title-voice-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let input = Arc::new(ScriptedListenInput::new([
            "how do I reset the router password",
        ]));
        // No .with_provider() — mirrors the live voice path.
        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()));

        svc.run_loop().await.unwrap();

        let session = storage.get_session(&session_id).await.unwrap();
        assert_eq!(
            session.title.as_deref(),
            Some("how do I reset the router"),
            "voice turn must derive a deterministic title without a provider"
        );
    }

    #[tokio::test]
    async fn run_loop_emits_contract_event_sequence_for_a_turn() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "seq-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let collector = EventCollector::default();
        let input = Arc::new(ScriptedListenInput::new(["tell me a joke"]));
        let svc = ChatService::new(agent, session_id.clone(), storage)
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink());

        svc.run_loop().await.unwrap();

        let events = collector.ndjson_events();

        // A prefix, not equality: the loop keeps cycling Wait/Listen until the script hits EOF.
        let states: Vec<WorkflowState> = events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::StateChanged { state } => Some(*state),
                _ => None,
            })
            .collect();
        let turn_states = &states[..4.min(states.len())];
        assert_eq!(
            turn_states,
            [
                WorkflowState::Wait,
                WorkflowState::Listen,
                WorkflowState::Thinking,
                WorkflowState::Speak,
            ],
            "the turn's state transitions must be Wait→Listen→Thinking→Speak; got {states:?}"
        );
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == WorkflowState::Thinking)
                .count(),
            1,
            "exactly one Thinking for one turn"
        );
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == WorkflowState::Speak)
                .count(),
            1,
            "exactly one Speak for one turn"
        );

        let transcripts: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::Transcript { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(transcripts, vec!["tell me a joke"], "one transcript event");

        let token_count = events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::Token { .. }))
            .count();
        assert!(
            token_count >= 1,
            "tokens must be streamed; got {token_count}"
        );

        let turn_complete_count = events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::TurnComplete { .. }))
            .count();
        assert_eq!(
            turn_complete_count, 1,
            "exactly one turn_complete on completion"
        );

        // `Ready` comes from the CLI after model load, not from run_loop.
        match events.last() {
            Some(WorkflowEvent::Exit { reason }) => assert_eq!(reason, "stdin_eof"),
            other => panic!("last event must be exit(stdin_eof); got {other:?}"),
        }
    }

    #[tokio::test]
    async fn thought_filter_tail_is_emitted_as_token_and_matches_persisted_text() {
        // MockAgent echoes this; the partial marker "<end_of_tu" is withheld until flush().
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "tail-token-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let collector = EventCollector::default();
        let input = Arc::new(ScriptedListenInput::new(["the code is 42<end_of_tu"]));
        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink());

        svc.run_loop().await.unwrap();

        let events = collector.events.lock().unwrap().clone();

        let streamed: String = events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::Token { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();

        let msgs = storage.get_messages(&session_id).await.unwrap();
        let assistant = msgs
            .iter()
            .find(|m| m.message.role == crate::models::domain::message::Role::Assistant)
            .expect("assistant turn must persist");

        assert_eq!(
            streamed, assistant.message.content,
            "the streamed Token events must reconstruct the full persisted reply, \
             including the ThoughtFilter tail flushed at stream end"
        );
        assert!(
            streamed.ends_with("<end_of_tu"),
            "the withheld tail must reach the Token stream; got {streamed:?}"
        );
    }

    #[tokio::test]
    async fn no_tail_is_withheld_when_the_reply_ends_on_ordinary_text() {
        // Mirror of the test above: a tail that cannot begin a marker must never be held.
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "no-tail-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let collector = EventCollector::default();
        let utterance = "the kettle is on";
        let input = Arc::new(ScriptedListenInput::new([utterance]));
        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink());

        svc.run_loop().await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        let tokens: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::Token { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();

        let msgs = storage.get_messages(&session_id).await.unwrap();
        let assistant = msgs
            .iter()
            .find(|m| m.message.role == crate::models::domain::message::Role::Assistant)
            .expect("assistant turn must persist");

        let streamed: String = tokens.concat();
        assert_eq!(
            streamed, assistant.message.content,
            "the streamed Token events must reconstruct the full persisted reply"
        );
        assert!(
            !tokens.is_empty(),
            "an ordinary reply must produce at least one Token before flush"
        );
        // MockAgent sends the reply as one chunk, so without holdback the first Token is all of it.
        assert_eq!(
            tokens[0], assistant.message.content,
            "the first Token must carry the whole single-chunk reply, not a \
             lookahead-truncated prefix"
        );
        assert_eq!(
            tokens.len(),
            1,
            "flush must contribute no Token when the reply ends on ordinary \
             text; got {tokens:?}"
        );
    }

    #[tokio::test]
    async fn finalize_persist_failure_keeps_loop_alive_and_skips_turn_complete() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(FailingAddStorage::new());
        let session_id = "persist-fail-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let collector = EventCollector::default();
        let svc = ChatService::new(agent, session_id.clone(), storage)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink());

        let stayed_conversational = svc
            .finalize_confirmed_turn(
                Ok(Ok(TurnOutcome {
                    text: "the answer is 42".to_string(),
                    usage: None,
                    stats: None,
                    total_latency_ms: 0,
                    used_tool: false,
                    tool_outcomes: Vec::new(),
                    barged_in: None,
                })),
                &mut svc.keep_request("what is the answer", None).await,
            )
            .await;

        assert!(
            stayed_conversational,
            "persist failure must NOT reset to wake-word mode — the reply was already spoken"
        );

        let events = collector.events.lock().unwrap().clone();

        let error_count = events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::Error { .. }))
            .count();
        assert_eq!(error_count, 1, "exactly one Error event on persist failure");

        let turn_complete_count = events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::TurnComplete { .. }))
            .count();
        assert_eq!(
            turn_complete_count, 0,
            "no TurnComplete when the turn failed to persist"
        );
    }

    /// An interruptible detector that activates at once, so every race is an interrupt.
    struct AlwaysInterruptDetector;

    #[async_trait::async_trait]
    impl StreamingWakeWordDetector for AlwaysInterruptDetector {
        async fn wait_for_activation_with_audio(
            &self,
        ) -> Result<crate::models::ports::wake_word::WakeWordActivation> {
            Ok(crate::models::ports::wake_word::WakeWordActivation {
                captured_audio: None,
                ..Default::default()
            })
        }
        fn supports_interruption(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn a_turn_interrupted_before_its_reply_keeps_the_request_and_emits_no_turn_complete() {
        let agent = Arc::new(MockAgent::new());
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "interrupt-session".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let collector = EventCollector::default();
        let input = Arc::new(ScriptedListenInput::new(["a long question"]));
        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_wake_word_detector(Arc::new(AlwaysInterruptDetector))
            .with_event_sink(collector.sink());

        // MockAgent sleeps 300ms before streaming, so the instant wake always wins.
        svc.run_loop().await.unwrap();

        assert_eq!(
            stored_rows(&storage, &session_id).await,
            vec![(Role::User, "a long question".to_string(), true)],
            "the request is kept and marked, with no empty reply under it"
        );

        let turn_complete_count = collector
            .ndjson_events()
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::TurnComplete { .. }))
            .count();
        assert_eq!(
            turn_complete_count, 0,
            "an interrupted turn must NOT emit turn_complete"
        );
    }

    // ── Barge-in: speaking over the reply ends the turn ──────────────────

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// What the fake mic was asked to do.
    #[derive(Default)]
    struct MicLog {
        holds: AtomicUsize,
        releases: AtomicUsize,
        readings: AtomicUsize,
    }

    impl MicLog {
        fn held(&self) -> bool {
            self.holds.load(Ordering::SeqCst) > self.releases.load(Ordering::SeqCst)
        }
    }

    /// Reads nothing until held open, like a closed mic; then hears the user talk over the
    /// first reply, and quiet after that.
    struct TalkOverFirstReply(Arc<MicLog>);

    impl SpeechEnergy for TalkOverFirstReply {
        fn recent_rms(&self, _window_ms: u64) -> Option<f32> {
            if !self.0.held() {
                return None;
            }
            let n = self.0.readings.fetch_add(1, Ordering::SeqCst);
            Some(if n < pond_voice::barge::CONSECUTIVE_WINDOWS as usize {
                0.5
            } else {
                0.0
            })
        }

        fn hold_mic(&self) -> MicHold {
            self.0.holds.fetch_add(1, Ordering::SeqCst);
            let log = self.0.clone();
            MicHold::new(move || {
                log.releases.fetch_add(1, Ordering::SeqCst);
            })
        }
    }

    /// Sets its flag when dropped, i.e. when the agent's stream is dropped.
    struct SetOnDrop(Arc<AtomicBool>);

    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// The first reply runs on for seconds, so only an ended turn stops it; then it echoes.
    struct LongFirstReply {
        calls: AtomicUsize,
        first_stream_dropped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl crate::models::ports::agent::Agent for LongFirstReply {
        async fn chat(
            &self,
            _request: crate::models::ports::agent::AgentRequest,
        ) -> Result<crate::models::ports::agent::AgentResponse> {
            anyhow::bail!("voice uses chat_stream")
        }

        async fn chat_stream(
            &self,
            request: crate::models::ports::agent::AgentRequest,
        ) -> Result<
            futures::stream::BoxStream<
                'static,
                Result<crate::models::ports::agent::AgentStreamEvent>,
            >,
        > {
            use crate::models::ports::agent::AgentStreamEvent as E;
            use futures::StreamExt;

            let session_id = request.session_id.clone();
            let model_role = request.model_role.clone();
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let dropped = SetOnDrop(self.first_stream_dropped.clone());
                let stream = async_stream::stream! {
                    let _dropped = dropped;
                    // More than one pass holds, so its start is said while the rest is written.
                    yield Ok(E::Text { content: "Monday will be sunny. ".repeat(10) });
                    tokio::time::sleep(Duration::from_millis(1_500)).await;
                    yield Ok(E::Text { content: "Tuesday brings rain. ".to_string() });
                    yield Ok(E::Done { session_id, model_role, usage: None, stats: None });
                };
                return Ok(stream.boxed());
            }
            let reply = format!("Echo: {}", request.message);
            let stream = async_stream::stream! {
                yield Ok(E::Text { content: reply });
                yield Ok(E::Done { session_id, model_role, usage: None, stats: None });
            };
            Ok(stream.boxed())
        }
    }

    /// A voice turn that reasons: reasoning frames, a think block in its text, then the answer.
    struct ReasonsAloud;

    #[async_trait::async_trait]
    impl crate::models::ports::agent::Agent for ReasonsAloud {
        async fn chat(
            &self,
            _request: crate::models::ports::agent::AgentRequest,
        ) -> Result<crate::models::ports::agent::AgentResponse> {
            anyhow::bail!("voice uses chat_stream")
        }

        async fn chat_stream(
            &self,
            request: crate::models::ports::agent::AgentRequest,
        ) -> Result<
            futures::stream::BoxStream<
                'static,
                Result<crate::models::ports::agent::AgentStreamEvent>,
            >,
        > {
            use crate::models::ports::agent::AgentStreamEvent as E;
            use futures::StreamExt;
            let (session_id, model_role) = (request.session_id, request.model_role);
            let stream = async_stream::stream! {
                yield Ok(E::Thinking { content: "SECRET plan: check the forecast first.".into() });
                yield Ok(E::Text { content: "<think>SECRET weighing it".into() });
                yield Ok(E::Text { content: " up</think>Tomorrow is sunny. ".into() });
                yield Ok(E::Text { content: "Take a hat.".into() });
                yield Ok(E::Done { session_id, model_role, usage: None, stats: None });
            };
            Ok(stream.boxed())
        }
    }

    #[tokio::test]
    async fn a_voice_turn_that_thinks_speaks_and_shows_none_of_its_reasoning() {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("thinks".to_string()).await.unwrap();
        let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let output = Arc::new(CapturingSpeak::default());
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(ReasonsAloud), "thinks".into(), storage.clone())
            .with_voice_input(Arc::new(ScriptedListenInput::new(["weather tomorrow?"])))
            .with_voice_output(output.clone())
            .with_event_sink(collector.sink())
            .with_spoken_observer({
                let said = said.clone();
                Arc::new(move |text: &str| said.lock().unwrap().push(text.to_string()))
            });

        run_bounded(&svc).await.unwrap();

        let said = said.lock().unwrap().join(" ");
        assert!(
            said.contains("Tomorrow is sunny") && said.contains("Take a hat"),
            "{said}"
        );
        assert!(!said.contains("SECRET"), "reasoning reached speech: {said}");
        let spoken = output.spoken.lock().unwrap().join(" ");
        assert!(!spoken.contains("SECRET"), "reasoning was played: {spoken}");
        let shown = format!("{:?}", collector.events.lock().unwrap());
        assert!(
            !shown.contains("SECRET"),
            "reasoning reached a screen: {shown}"
        );
        let kept = storage.get_messages("thinks").await.unwrap();
        assert!(kept.iter().all(|m| !m.message.content.contains("SECRET")));
    }

    /// One `listen()`: the onset it was primed with, and the state of things when it ran.
    struct Capture {
        onset: Option<Instant>,
        at: Instant,
        mic_held: bool,
        first_reply_dropped: bool,
    }

    /// Scripted speech that records every capture.
    struct RecordingInput {
        script: std::sync::Mutex<std::collections::VecDeque<Option<String>>>,
        onset: std::sync::Mutex<Option<Instant>>,
        captures: std::sync::Mutex<Vec<Capture>>,
        mic: Arc<MicLog>,
        first_reply_dropped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl VoiceInput for RecordingInput {
        async fn listen(&self) -> Result<Option<String>> {
            self.captures.lock().unwrap().push(Capture {
                onset: self.onset.lock().unwrap().take(),
                at: Instant::now(),
                mic_held: self.mic.held(),
                first_reply_dropped: self.first_reply_dropped.load(Ordering::SeqCst),
            });
            Ok(self.script.lock().unwrap().pop_front().flatten())
        }

        fn prime_with_onset(&self, onset: Instant) {
            *self.onset.lock().unwrap() = Some(onset);
        }
    }

    /// Activates on the listed calls (1-based) and otherwise never.
    struct ActivatesOn(AtomicUsize, &'static [usize]);

    #[async_trait::async_trait]
    impl StreamingWakeWordDetector for ActivatesOn {
        async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
            let call = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            if !self.1.contains(&call) {
                std::future::pending::<()>().await;
            }
            Ok(WakeWordActivation {
                captured_audio: None,
                ..Default::default()
            })
        }
    }

    struct BargeInRun {
        persisted: Vec<SessionMessage>,
        events: Vec<WorkflowEvent>,
        captures: Vec<Capture>,
        spoken: Vec<String>,
        mic: Arc<MicLog>,
    }

    /// Ask a question, talk over the first sentence of the answer, then ask the follow-up.
    async fn talk_over_the_reply(detector: Arc<dyn StreamingWakeWordDetector>) -> BargeInRun {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "barge-in".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let mic = Arc::new(MicLog::default());
        let first_reply_dropped = Arc::new(AtomicBool::new(false));
        let input = Arc::new(RecordingInput {
            script: std::sync::Mutex::new(
                [
                    Some("what is the weather this week"),
                    Some("what about saturday"),
                    None,
                ]
                .into_iter()
                .map(|s| s.map(str::to_string))
                .collect(),
            ),
            onset: std::sync::Mutex::new(None),
            captures: std::sync::Mutex::new(Vec::new()),
            mic: mic.clone(),
            first_reply_dropped: first_reply_dropped.clone(),
        });
        let output = Arc::new(CapturingSpeak::default());
        let collector = EventCollector::default();
        let agent = Arc::new(LongFirstReply {
            calls: AtomicUsize::new(0),
            first_stream_dropped: first_reply_dropped,
        });

        let svc = ChatService::new(agent, session_id.clone(), storage.clone())
            .with_voice_input(input.clone())
            .with_voice_output(output.clone())
            .with_speech_energy(Arc::new(TalkOverFirstReply(mic.clone())))
            .with_wake_word_detector(detector)
            .with_event_sink(collector.sink());

        tokio::time::timeout(Duration::from_secs(10), svc.run_loop())
            .await
            .expect("the loop must not hang on a barge-in")
            .unwrap();

        let captures = std::mem::take(&mut *input.captures.lock().unwrap());
        let spoken = output.spoken.lock().unwrap().clone();
        BargeInRun {
            persisted: storage.get_messages(&session_id).await.unwrap(),
            events: collector.ndjson_events(),
            captures,
            spoken,
            mic,
        }
    }

    fn assert_the_barge_in_ended_the_turn(run: &BargeInRun) {
        let persisted: Vec<(Role, &str)> = run
            .persisted
            .iter()
            .map(|m| (m.message.role.clone(), m.message.content.as_str()))
            .collect();
        assert_eq!(
            persisted,
            vec![
                (Role::User, "what is the weather this week"),
                (
                    Role::Assistant,
                    "Monday will be sunny. ".repeat(10).as_str()
                ),
                (Role::User, "what about saturday"),
                (Role::Assistant, "Echo: what about saturday"),
            ],
        );
        let marked: Vec<bool> = run
            .persisted
            .iter()
            .map(|m| m.note.as_ref().is_some_and(|n| n.interrupted))
            .collect();
        assert_eq!(
            marked,
            [false, true, false, false],
            "the interrupted reply must not pass for a completed one"
        );
        assert!(
            !run.spoken.iter().any(|s| s.contains("Tuesday")),
            "synthesis went on after the barge-in: {:?}",
            run.spoken
        );
        let completed = run
            .events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::TurnComplete { .. }))
            .count();
        assert_eq!(completed, 1, "only the follow-up turn completed");

        let follow_up = &run.captures[1];
        assert!(
            follow_up.first_reply_dropped,
            "the interrupted reply was still generating when the follow-up capture began"
        );
        let onset = follow_up
            .onset
            .expect("the follow-up capture must start from the barge-in onset, not from now");
        let debounce_and_pre_roll = Duration::from_millis(
            pond_voice::barge::POLL_MS * (pond_voice::barge::CONSECUTIVE_WINDOWS as u64 - 1)
                + pond_voice::barge::WINDOW_MS
                + pond_voice::barge::ONSET_PRE_ROLL_MS,
        );
        assert!(
            follow_up.at.duration_since(onset) >= debounce_and_pre_roll,
            "the capture must reach back past the debounce to the pre-roll; it reached {:?}",
            follow_up.at.duration_since(onset)
        );
        assert!(
            follow_up.mic_held,
            "the mic was let go before the follow-up capture, losing what was said meanwhile"
        );
        assert!(
            run.captures[0].onset.is_none() && run.captures[2..].iter().all(|c| c.onset.is_none()),
            "only the capture after a barge-in starts in the past"
        );
        assert_eq!(
            run.mic.holds.load(Ordering::SeqCst),
            run.mic.releases.load(Ordering::SeqCst),
            "every mic hold must be released"
        );
    }

    /// With no wake-word detector nothing else listens mid-reply, so the watch must open the mic.
    #[tokio::test]
    async fn a_barge_in_ends_the_turn_unpersisted_and_captures_from_its_onset() {
        let run = talk_over_the_reply(Arc::new(InstantActivation)).await;
        assert_the_barge_in_ended_the_turn(&run);
    }

    #[tokio::test]
    async fn a_barge_in_ends_the_turn_the_same_way_while_a_wake_word_detector_races_it() {
        // 1: the first wake word. 2, 3: the races during each reply, which must not fire.
        // 4: back to Wait once the script runs out, so the loop reaches end of input.
        let run = talk_over_the_reply(Arc::new(ActivatesOn(AtomicUsize::new(0), &[1, 4]))).await;
        assert_the_barge_in_ended_the_turn(&run);
    }

    // ── Interrupt watch: the ear's interrupts in place of the energy barge-in ──

    use crate::models::mocks::mock_interrupt_watch::MockInterruptWatch;
    use crate::models::ports::interrupt::Interrupt;
    use crate::shared::domain::agent::VoiceSpeaker;

    fn interrupts_of(events: &[WorkflowEvent]) -> Vec<InterruptReason> {
        events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::Interrupt { why } => Some(*why),
                _ => None,
            })
            .collect()
    }

    fn scripted_input(
        lines: &[Option<&str>],
        mic: &Arc<MicLog>,
        dropped: &Arc<AtomicBool>,
    ) -> Arc<RecordingInput> {
        Arc::new(RecordingInput {
            script: std::sync::Mutex::new(lines.iter().map(|l| l.map(str::to_string)).collect()),
            onset: std::sync::Mutex::new(None),
            captures: std::sync::Mutex::new(Vec::new()),
            mic: mic.clone(),
            first_reply_dropped: dropped.clone(),
        })
    }

    #[tokio::test]
    async fn an_interrupt_watch_ends_the_turn_as_a_barge_in_does_and_says_why() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "watched".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let mic = Arc::new(MicLog::default());
        let dropped = Arc::new(AtomicBool::new(false));
        let input = scripted_input(
            &[
                Some("what is the weather this week"),
                Some("what about saturday"),
                None,
            ],
            &mic,
            &dropped,
        );
        let output = Arc::new(CapturingSpeak::default());
        let collector = EventCollector::default();
        let watch = Arc::new(MockInterruptWatch::default());
        let fired_onset = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let steer = {
            let (watch, fired_onset) = (watch.clone(), fired_onset.clone());
            move |e: &WorkflowEvent| {
                let mut slot = fired_onset.lock().unwrap();
                if is_state(e, WorkflowState::Speak) && slot.is_none() {
                    let onset = Instant::now() - Duration::from_millis(250);
                    *slot = Some(onset);
                    watch.fire(Interrupt {
                        onset,
                        why: InterruptReason::WakeWord,
                    });
                }
            }
        };
        let svc = ChatService::new(
            Arc::new(LongFirstReply {
                calls: AtomicUsize::new(0),
                first_stream_dropped: dropped.clone(),
            }),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(input.clone())
        .with_voice_output(output.clone())
        // Loud from the first poll: it would barge in if the energy watch ran at all.
        .with_speech_energy(Arc::new(TalkOverFirstReply(mic.clone())))
        .with_interrupt_watch(watch.clone())
        .with_event_sink(steering_sink(&collector, steer));

        run_bounded(&svc).await.unwrap();

        assert_eq!(
            stored_rows(&storage, &session_id).await,
            vec![
                (Role::User, "what is the weather this week".into(), false),
                (Role::Assistant, "Monday will be sunny. ".repeat(10), true),
                (Role::User, "what about saturday".into(), false),
                (Role::Assistant, "Echo: what about saturday".into(), false),
            ]
        );
        let events = collector.events.lock().unwrap().clone();
        assert_eq!(interrupts_of(&events), vec![InterruptReason::WakeWord]);
        assert_eq!(turn_completes(&events), 1);
        let interrupt = events
            .iter()
            .position(|e| matches!(e, WorkflowEvent::Interrupt { .. }))
            .unwrap();
        assert!(
            is_state(&events[interrupt + 1], WorkflowState::Listen),
            "the follow-up listens straight after the interrupt: {:?}",
            &events[interrupt..]
        );
        assert!(!output
            .spoken
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("Tuesday")));

        let captures = input.captures.lock().unwrap();
        assert_eq!(
            captures[1].onset,
            *fired_onset.lock().unwrap(),
            "the follow-up capture starts at the interrupt's own onset"
        );
        assert!(captures[1].first_reply_dropped);
        assert_eq!(
            mic.holds.load(Ordering::SeqCst),
            0,
            "with a watch, the energy barge-in must never open the mic"
        );
        assert_eq!(watch.waiting(), 0, "every turn's watch was dropped with it");
    }

    /// Thinks without end on the first call; echoes afterwards.
    struct ThinksForeverFirst(AtomicUsize);

    #[async_trait::async_trait]
    impl crate::models::ports::agent::Agent for ThinksForeverFirst {
        async fn chat(
            &self,
            _request: AgentRequest,
        ) -> Result<crate::shared::domain::agent::AgentResponse> {
            anyhow::bail!("voice uses chat_stream")
        }

        async fn chat_stream(
            &self,
            request: AgentRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<AgentStreamEvent>>> {
            let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
            let (session_id, model_role) = (request.session_id.clone(), request.model_role.clone());
            let reply = format!("Echo: {}", request.message);
            let stream = async_stream::stream! {
                if first {
                    std::future::pending::<()>().await;
                }
                yield Ok(AgentStreamEvent::Text { content: reply });
                yield Ok(AgentStreamEvent::Done { session_id, model_role, usage: None, stats: None });
            };
            Ok(stream.boxed())
        }
    }

    #[tokio::test]
    async fn the_wake_word_interrupts_a_turn_that_is_still_thinking() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "watched-thinking".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let mic = Arc::new(MicLog::default());
        let dropped = Arc::new(AtomicBool::new(false));
        let input = scripted_input(
            &[Some("plan my week"), Some("what about tomorrow"), None],
            &mic,
            &dropped,
        );
        let collector = EventCollector::default();
        let watch = Arc::new(MockInterruptWatch::default());
        let firing = {
            let watch = watch.clone();
            tokio::spawn(async move {
                while watch.waiting() == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                watch.fire(Interrupt {
                    onset: Instant::now(),
                    why: InterruptReason::WakeWord,
                });
            })
        };
        let svc = ChatService::new(
            Arc::new(ThinksForeverFirst(AtomicUsize::new(0))),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(input.clone())
        .with_voice_output(Arc::new(CapturingSpeak::default()))
        .with_interrupt_watch(watch)
        .with_event_sink(collector.sink());

        run_bounded(&svc).await.unwrap();
        firing.await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        assert_eq!(interrupts_of(&events), vec![InterruptReason::WakeWord]);
        let states = states_of(&events);
        assert!(
            !states[..states
                .iter()
                .position(|s| *s == WorkflowState::Thinking)
                .unwrap()
                + 2]
                .contains(&WorkflowState::Speak),
            "interrupted before it spoke: {states:?}"
        );
        assert_eq!(
            stored_rows(&storage, &session_id).await,
            vec![
                (Role::User, "plan my week".into(), true),
                (Role::User, "what about tomorrow".into(), false),
                (Role::Assistant, "Echo: what about tomorrow".into(), false),
            ]
        );
        assert!(input.captures.lock().unwrap()[1].onset.is_some());
    }

    #[tokio::test]
    async fn the_state_observer_hears_every_state_the_loop_announces() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "observed".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(MockAgent::new()), session_id, storage)
            .with_voice_input(Arc::new(ScriptedListenInput::new(["hello", "and again"])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_event_sink(collector.sink())
            .with_state_observer({
                let heard = heard.clone();
                Arc::new(move |state| heard.lock().unwrap().push(state))
            });

        run_bounded(&svc).await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        let heard = heard.lock().unwrap().clone();
        assert_eq!(heard, states_of(&events));
        assert!(heard.contains(&WorkflowState::Thinking) && heard.contains(&WorkflowState::Speak));
    }

    #[tokio::test]
    async fn a_session_made_on_the_first_turn_exists_only_once_somebody_talks() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let quiet = ChatService::new(Arc::new(MockAgent::new()), "quiet".into(), storage.clone())
            .with_voice_input(Arc::new(ScriptedListenInput::new([])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_session_on_first_turn();
        run_bounded(&quiet).await.unwrap();
        assert!(storage.get_session("quiet").await.is_err(), "nobody spoke");

        let spoken = ChatService::new(Arc::new(MockAgent::new()), "spoken".into(), storage.clone())
            .with_voice_input(Arc::new(ScriptedListenInput::new(["hello"])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_session_on_first_turn();
        run_bounded(&spoken).await.unwrap();
        assert_eq!(storage.get_messages("spoken").await.unwrap().len(), 2);
    }

    /// Wakes once per scripted speaker, then as the last one again, so the script's end ends it.
    struct WakesInTurn(std::sync::Mutex<std::collections::VecDeque<Option<VoiceSpeaker>>>);

    #[async_trait::async_trait]
    impl StreamingWakeWordDetector for WakesInTurn {
        async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
            let speaker = {
                let mut queue = self.0.lock().unwrap();
                if queue.len() > 1 {
                    queue.pop_front().flatten()
                } else {
                    queue.front().cloned().flatten()
                }
            };
            Ok(WakeWordActivation {
                speaker,
                endpointed: true,
                ..Default::default()
            })
        }
        fn supports_interruption(&self) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn a_recognised_voice_makes_the_turn_its_own_and_another_voice_gets_a_new_session() {
        use crate::user_data::domain::session::IdentificationSource;
        let speaker = |id: &str| {
            Some(VoiceSpeaker {
                profile_id: id.into(),
                name: id.into(),
            })
        };
        let storage = Arc::new(InMemorySessionStorage::new());
        let agent = Arc::new(MockAgent::new());
        let collector = EventCollector::default();
        let context: SpeakerContext = Arc::new(|id: String| {
            Box::pin(async move {
                Some(crate::prompts::ProfileContext {
                    speaker_name: Some(format!("{id} herself")),
                    birthday: None,
                    language: None,
                    atypical_speech: false,
                    member_notes: Vec::new(),
                })
            })
        });
        let svc = ChatService::new(agent.clone(), "room".into(), storage.clone())
            .with_voice_input(Arc::new(ScriptedListenInput::new(["hello", "", "hi"])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_wake_word_detector(Arc::new(WakesInTurn(std::sync::Mutex::new(
                [speaker("amina"), speaker("zawadi")].into(),
            ))))
            .with_event_sink(collector.sink())
            .with_session_on_first_turn()
            .with_voice_identity(context);

        run_bounded(&svc).await.unwrap();

        let room = storage.get_session_identity("room").await.unwrap();
        assert_eq!(room.profile_id.as_deref(), Some("amina"));
        assert_eq!(room.source, IdentificationSource::Voice);
        let moved = svc.session_id();
        assert_ne!(
            moved, "room",
            "Zawadi's wake moved the loop to a session of her own"
        );
        let hers = storage.get_session_identity(&moved).await.unwrap();
        assert_eq!(hers.profile_id.as_deref(), Some("zawadi"));
        let last = agent.last_request().unwrap();
        assert_eq!(last.session_id, moved);
        assert_eq!(last.profile_scope, ProfileScope::Owner("zawadi".into()));
        assert_eq!(
            last.profile_context.and_then(|c| c.speaker_name).as_deref(),
            Some("zawadi herself")
        );
        let events = collector.events.lock().unwrap().clone();
        assert!(events
            .iter()
            .any(|e| matches!(e, WorkflowEvent::Ready { session_id } if *session_id == moved)));
    }

    /// Hears each scripted line, and whether its voice was one nobody recognised.
    struct FollowUps {
        lines: std::sync::Mutex<std::collections::VecDeque<(&'static str, bool)>>,
        unrecognised: std::sync::Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl VoiceInput for FollowUps {
        async fn listen(&self) -> Result<Option<String>> {
            let next = self.lines.lock().unwrap().pop_front();
            *self.unrecognised.lock().unwrap() = next.is_some_and(|(_, unknown)| unknown);
            Ok(next.map(|(line, _)| line.to_string()))
        }

        fn take_unrecognised_follow_up(&self) -> bool {
            std::mem::take(&mut *self.unrecognised.lock().unwrap())
        }
    }

    /// In a home of one an unrecognised wake is that member's, so refusing would protect nothing.
    #[tokio::test]
    async fn an_unrecognised_follow_up_is_marked_only_where_such_a_voice_is_nobodys() {
        for (living_here, marked) in [(2, true), (1, false)] {
            let agent = Arc::new(AsksAgain::default());
            let context: SpeakerContext =
                Arc::new(|_: String| Box::pin(async { None::<crate::prompts::ProfileContext> }));
            let input = FollowUps {
                lines: std::sync::Mutex::new(
                    [
                        ("what is the weather", false),
                        ("use the kitchen speaker", true),
                        ("use the hall speaker", false),
                    ]
                    .into(),
                ),
                unrecognised: std::sync::Mutex::new(false),
            };
            let svc = ChatService::new(
                agent.clone(),
                "room".into(),
                Arc::new(InMemorySessionStorage::new()),
            )
            .with_voice_input(Arc::new(input))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_wake_word_detector(Arc::new(WakesInTurn(std::sync::Mutex::new(
                [Some(VoiceSpeaker {
                    profile_id: "grace".into(),
                    name: "Grace".into(),
                })]
                .into(),
            ))))
            .with_session_on_first_turn()
            .with_voice_identity(context)
            .with_unrecognised_scope(unrecognised_voice_scope(Some(members(living_here).await)));

            run_bounded(&svc).await.unwrap();

            let requests = agent.requests.lock().unwrap();
            let marks: Vec<bool> = requests.iter().map(|r| r.unknown_follow_up).collect();
            assert_eq!(marks, [false, marked, false], "{living_here} living here");
            for request in requests.iter() {
                assert_eq!(request.profile_scope, ProfileScope::Owner("grace".into()));
            }
        }
    }

    /// Another writer holds the database until Goose speaks, so nothing written before then lands:
    /// not the session row, or, when an abandoned insert of it did land, not where it began.
    #[tokio::test]
    async fn a_first_turn_the_database_was_too_busy_for_is_kept_whole_at_its_end() {
        for row_landed in [false, true] {
            let storage = Arc::new(InMemorySessionStorage::new());
            if row_landed {
                storage.create_session("busy".to_string()).await.unwrap();
            }
            storage.set_locked(true);
            let context: SpeakerContext =
                Arc::new(|_: String| Box::pin(async { None::<crate::prompts::ProfileContext> }));
            let collector = EventCollector::default();
            let unlocking = storage.clone();
            let svc = ChatService::new(Arc::new(MockAgent::new()), "busy".into(), storage.clone())
                .with_voice_input(Arc::new(ScriptedListenInput::new(["hello"])))
                .with_voice_output(Arc::new(CapturingSpeak::default()))
                .with_wake_word_detector(Arc::new(WakesInTurn(std::sync::Mutex::new(
                    [Some(VoiceSpeaker {
                        profile_id: "amina".into(),
                        name: "Amina".into(),
                    })]
                    .into(),
                ))))
                .with_event_sink(steering_sink(&collector, move |event| {
                    if is_state(event, WorkflowState::Speak) {
                        unlocking.set_locked(false);
                    }
                }))
                .with_session_on_first_turn()
                .with_surface(SessionSurface::Room)
                .with_voice_identity(context);

            run_bounded(&svc).await.unwrap();

            let rows = stored_rows(&storage, "busy").await;
            assert_eq!(rows.len(), 2, "row_landed={row_landed}: {rows:?}");
            assert_eq!(rows[0].1, "hello");
            assert_eq!(turn_completes(&collector.events.lock().unwrap()), 1);
            assert_eq!(
                storage.get_session("busy").await.unwrap().surface,
                Some(SessionSurface::Room),
                "row_landed={row_landed}"
            );
            let owner = storage.get_session_identity("busy").await.unwrap();
            assert_eq!(
                owner.profile_id.as_deref(),
                Some("amina"),
                "row_landed={row_landed}"
            );
        }
    }

    #[tokio::test]
    async fn the_spoken_observer_hears_each_unit_the_loop_says() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "spoken".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let svc = ChatService::new(Arc::new(MockAgent::new()), session_id, storage)
            .with_voice_input(Arc::new(ScriptedListenInput::new(["hello"])))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_spoken_observer({
                let said = said.clone();
                Arc::new(move |text: &str| said.lock().unwrap().push(text.to_string()))
            });

        run_bounded(&svc).await.unwrap();

        let said = said.lock().unwrap().join(" ");
        assert!(said.contains("Echo: hello"), "{said:?}");
    }

    /// Wakes once, recognising `who`, then never again.
    struct WakesAs(std::sync::Mutex<Option<Option<VoiceSpeaker>>>);

    #[async_trait::async_trait]
    impl StreamingWakeWordDetector for WakesAs {
        async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
            let Some(speaker) = self.0.lock().unwrap().take() else {
                return std::future::pending().await;
            };
            Ok(WakeWordActivation {
                speaker,
                endpointed: true,
                ..Default::default()
            })
        }
        fn supports_interruption(&self) -> bool {
            false
        }
    }

    async fn wake_events(who: Option<VoiceSpeaker>, watched: bool) -> Vec<WorkflowEvent> {
        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("woken".to_string()).await.unwrap();
        let collector = EventCollector::default();
        let mut svc = ChatService::new(Arc::new(MockAgent::new()), "woken".to_string(), storage)
            .with_voice_input(Arc::new(ScriptedListenInput::new([])))
            .with_wake_word_detector(Arc::new(WakesAs(std::sync::Mutex::new(Some(who)))))
            .with_event_sink(collector.sink());
        if watched {
            svc = svc.with_interrupt_watch(Arc::new(MockInterruptWatch::default()));
        }
        run_bounded(&svc).await.unwrap();
        let events = collector.events.lock().unwrap().clone();
        events
    }

    #[tokio::test]
    async fn a_wake_is_announced_with_who_was_heard_only_where_a_watch_runs() {
        let ana = VoiceSpeaker {
            profile_id: "p-ana".to_string(),
            name: "Ana".to_string(),
        };
        let events = wake_events(Some(ana.clone()), true).await;
        let wake = events
            .iter()
            .position(|e| matches!(e, WorkflowEvent::Wake { .. }))
            .expect("a wake event");
        assert!(matches!(&events[wake], WorkflowEvent::Wake { who: Some(w) } if *w == ana));
        assert!(is_state(&events[wake - 1], WorkflowState::Wait));
        assert!(is_state(&events[wake + 1], WorkflowState::Listen));

        let unwatched = wake_events(Some(ana), false).await;
        assert!(
            !unwatched.iter().any(|e| matches!(
                e,
                WorkflowEvent::Wake { .. } | WorkflowEvent::Interrupt { .. }
            )),
            "without a watch the event stream is the older contract: {unwatched:?}"
        );
    }

    #[tokio::test]
    async fn the_shells_interrupt_button_is_announced_where_a_watch_runs() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "watched-button".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let svc = ChatService::new(
            Arc::new(EndlessReplyAgent),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new(["tell me a long story"])))
        .with_voice_output(Arc::new(StopCountingSpeak::default()))
        .with_control(control.clone())
        .with_interrupt_watch(Arc::new(MockInterruptWatch::default()))
        .with_event_sink(steering_sink(&collector, move |event| {
            if is_state(event, WorkflowState::Speak) {
                control.interrupt();
            }
        }));

        run_bounded(&svc).await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        assert_eq!(interrupts_of(&events), vec![InterruptReason::Button]);
        assert_eq!(stored_rows(&storage, &session_id).await, cut_story());
    }

    #[tokio::test]
    async fn a_reply_heard_out_releases_the_mic_and_reports_no_barge_in() {
        struct Quiet(Arc<MicLog>);
        impl SpeechEnergy for Quiet {
            fn recent_rms(&self, _window_ms: u64) -> Option<f32> {
                Some(0.0)
            }
            fn hold_mic(&self) -> MicHold {
                self.0.holds.fetch_add(1, Ordering::SeqCst);
                let log = self.0.clone();
                MicHold::new(move || {
                    log.releases.fetch_add(1, Ordering::SeqCst);
                })
            }
        }

        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("heard-out".into()).await.unwrap();
        let mic = Arc::new(MicLog::default());
        let svc = ChatService::new(Arc::new(MockAgent::new()), "heard-out".into(), storage)
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_speech_energy(Arc::new(Quiet(mic.clone())));

        let outcome = svc
            .stream_response_inner("One. Two.".to_string(), Instant::now())
            .await
            .unwrap();
        assert!(outcome.barged_in.is_none());
        assert_eq!(outcome.text, "Echo: One. Two.");
        assert_eq!(
            mic.holds.load(Ordering::SeqCst),
            1,
            "the reply must hold the mic"
        );
        assert_eq!(
            mic.releases.load(Ordering::SeqCst),
            1,
            "a finished reply must let go of the mic"
        );
    }

    /// A tool running between sentences plays nothing, so talk then is not over the reply.
    #[tokio::test]
    async fn talk_while_nothing_plays_between_sentences_is_not_a_barge_in() {
        struct Loud(Arc<MicLog>);
        impl SpeechEnergy for Loud {
            fn recent_rms(&self, _window_ms: u64) -> Option<f32> {
                Some(0.5)
            }
            fn hold_mic(&self) -> MicHold {
                self.0.holds.fetch_add(1, Ordering::SeqCst);
                let log = self.0.clone();
                MicHold::new(move || {
                    log.releases.fetch_add(1, Ordering::SeqCst);
                })
            }
        }
        #[derive(Default)]
        struct NothingPlaying(CapturingSpeak);
        #[async_trait::async_trait]
        impl VoiceOutput for NothingPlaying {
            async fn speak(&self, text: &str) -> Result<()> {
                self.0.speak(text).await
            }
            fn is_playing(&self) -> Option<bool> {
                Some(false)
            }
        }

        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("between".into()).await.unwrap();
        let mic = Arc::new(MicLog::default());
        let agent = Arc::new(LongFirstReply {
            calls: AtomicUsize::new(0),
            first_stream_dropped: Arc::new(AtomicBool::new(false)),
        });
        let svc = ChatService::new(agent, "between".into(), storage)
            .with_voice_output(Arc::new(NothingPlaying::default()))
            .with_speech_energy(Arc::new(Loud(mic.clone())));

        let outcome = svc
            .stream_response_inner("what is the weather this week".to_string(), Instant::now())
            .await
            .unwrap();
        assert!(
            outcome.barged_in.is_none(),
            "talk over silence ended the turn"
        );
        assert!(outcome.text.contains("Tuesday"), "got {:?}", outcome.text);
        assert_eq!(
            mic.holds.load(Ordering::SeqCst),
            mic.releases.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn pipelined_tts_streams_synthesis_and_playback_concurrently() {
        #[derive(Default)]
        struct MockPipelinedVoice {
            actions: std::sync::Mutex<Vec<String>>,
        }

        #[async_trait::async_trait]
        impl VoiceOutput for MockPipelinedVoice {
            async fn speak(&self, text: &str) -> Result<()> {
                self.actions.lock().unwrap().push(format!("speak:{text}"));
                Ok(())
            }
            async fn synthesize(&self, text: &str) -> Result<Option<Vec<u8>>> {
                self.actions.lock().unwrap().push(format!("synth:{text}"));
                Ok(Some(text.as_bytes().to_vec()))
            }
            async fn play_audio(&self, audio: Vec<u8>) -> Result<()> {
                let text = String::from_utf8_lossy(&audio).to_string();
                self.actions.lock().unwrap().push(format!("play:{text}"));
                Ok(())
            }
        }

        let storage = Arc::new(InMemorySessionStorage::new());
        storage.create_session("stream-tts".into()).await.unwrap();
        let voice = Arc::new(MockPipelinedVoice::default());
        let svc = ChatService::new(Arc::new(MockAgent::new()), "stream-tts".into(), storage)
            .with_voice_output(voice.clone());

        let outcome = svc
            .stream_response_inner(
                "Hello world. How are you today?".to_string(),
                Instant::now(),
            )
            .await
            .unwrap();
        assert!(outcome.barged_in.is_none());
        let actions = voice.actions.lock().unwrap().clone();
        assert!(
            actions.iter().any(|a| a.starts_with("synth:")),
            "expected synthesis actions, got {actions:?}"
        );
        assert!(
            actions.iter().any(|a| a.starts_with("play:")),
            "expected playback actions, got {actions:?}"
        );
    }

    // ── Shell control: stdin `interrupt` and `stop` ───────────────────────

    /// Speaks one sentence, then never finishes: a reply long enough to interrupt.
    struct EndlessReplyAgent;

    #[async_trait::async_trait]
    impl Agent for EndlessReplyAgent {
        async fn chat(
            &self,
            _request: AgentRequest,
        ) -> Result<crate::shared::domain::agent::AgentResponse> {
            unreachable!("the voice loop streams")
        }

        async fn chat_stream(
            &self,
            _request: AgentRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<AgentStreamEvent>>> {
            let stream = async_stream::stream! {
                yield Ok(AgentStreamEvent::Text {
                    content: "Once upon a time, a goose sat in a pond.".to_string(),
                });
                std::future::pending::<()>().await;
            };
            Ok(stream.boxed())
        }
    }

    /// What a conversation holds: who, their words, and whether the turn was cut there.
    async fn stored_rows(
        storage: &InMemorySessionStorage,
        session_id: &str,
    ) -> Vec<(crate::models::domain::message::Role, String, bool)> {
        let messages = storage.get_messages(session_id).await.unwrap();
        messages
            .into_iter()
            .map(|m| {
                let cut = m.note.is_some_and(|n| n.interrupted);
                (m.message.role, m.message.content, cut)
            })
            .collect()
    }

    /// `EndlessReplyAgent`'s turn, cut once it began speaking.
    fn cut_story() -> Vec<(crate::models::domain::message::Role, String, bool)> {
        use crate::models::domain::message::Role;
        vec![
            (Role::User, "tell me a long story".into(), false),
            (
                Role::Assistant,
                "Once upon a time, a goose sat in a pond.".into(),
                true,
            ),
        ]
    }

    /// Speaks until it is stopped, as a long answer read aloud does.
    #[derive(Default)]
    struct HeldSpeak(tokio::sync::Notify);

    #[async_trait::async_trait]
    impl VoiceOutput for HeldSpeak {
        async fn speak(&self, _text: &str) -> Result<()> {
            self.0.notified().await;
            Ok(())
        }
    }

    /// The first turn sets a reminder and answers whole; the second only answers.
    #[derive(Default)]
    struct SetsAReminderFirst(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl Agent for SetsAReminderFirst {
        async fn chat(
            &self,
            _request: AgentRequest,
        ) -> Result<crate::shared::domain::agent::AgentResponse> {
            unreachable!("the voice loop streams")
        }

        async fn chat_stream(
            &self,
            request: AgentRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<AgentStreamEvent>>> {
            let first = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let stream = async_stream::stream! {
                if first {
                    yield Ok(AgentStreamEvent::ToolResult {
                        id: "t1".to_string(),
                        tool: "giap-reminders__set_reminder".to_string(),
                        content: "set".to_string(),
                        card: None,
                        keep: None,
                        outcome: Some(Receipt::set("reminder", "Get glue", Some("r1".to_string()))),
                        failed: false,
                    });
                }
                yield Ok(AgentStreamEvent::Text {
                    content: format!("Here is all of it: {}.", request.message),
                });
                yield Ok(AgentStreamEvent::Done {
                    session_id: request.session_id.clone(),
                    model_role: request.model_role.clone(),
                    usage: Some(crate::models::ports::provider::UsageStats {
                        prompt_tokens: 11,
                        completion_tokens: 7,
                        ..Default::default()
                    }),
                    stats: None,
                });
            };
            Ok(stream.boxed())
        }
    }

    /// A whole answer was written and was being read out when "Goose" was said again: both the
    /// question and the answer used to vanish from the conversation.
    #[tokio::test]
    async fn an_answer_cut_while_it_is_read_out_stays_with_its_request() {
        use crate::models::domain::message::Role;
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "read-out".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let watch = Arc::new(MockInterruptWatch::default());
        let collector = EventCollector::default();
        let control = VoiceControl::new();
        let (firing, stopping) = (watch.clone(), control.clone());
        let turns = std::sync::atomic::AtomicUsize::new(0);
        let svc = ChatService::new(
            Arc::new(SetsAReminderFirst::default()),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new([
            "how far is it",
            "and by bus",
        ])))
        .with_voice_output(Arc::new(HeldSpeak::default()))
        .with_control(control)
        .with_interrupt_watch(watch)
        .with_event_sink(steering_sink(&collector, move |event| {
            if is_state(event, WorkflowState::Speak) {
                match turns.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => {
                        let watch = firing.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                            watch.fire(Interrupt {
                                onset: std::time::Instant::now(),
                                why: InterruptReason::WakeWord,
                            });
                        });
                    }
                    _ => stopping.stop(StopReason::Requested),
                }
            }
        }));

        run_bounded(&svc).await.unwrap();

        assert_eq!(
            stored_rows(&storage, &session_id).await,
            vec![
                (Role::User, "how far is it".into(), false),
                (
                    Role::Assistant,
                    "Here is all of it: how far is it.".into(),
                    true
                ),
                (Role::User, "and by bus".into(), false),
                (
                    Role::Assistant,
                    "Here is all of it: and by bus.".into(),
                    true
                ),
            ]
        );
        let rows = storage.get_messages(&session_id).await.unwrap();
        let receipts = |i: usize| rows[i].note.as_ref().unwrap().receipts.len();
        assert_eq!(
            (receipts(1), receipts(3)),
            (1, 0),
            "a receipt stays with its own reply"
        );
        assert_eq!(rows[1].completion_tokens, Some(7));
        assert_eq!(
            storage
                .get_session(&session_id)
                .await
                .unwrap()
                .title
                .as_deref(),
            Some("how far is it")
        );
        assert_eq!(turn_completes(&collector.events.lock().unwrap()), 0);
    }

    /// The first reply set a reminder and was cut; neither its own row nor the next answer may
    /// carry what its tools did.
    #[tokio::test]
    async fn a_cut_reply_leaves_no_tool_outcome_under_itself_or_the_next_answer() {
        use crate::user_data::domain::session::{IdentificationSource, SessionIdentity};
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "cut-outcomes".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        storage
            .set_session_identity(
                &session_id,
                &SessionIdentity {
                    profile_id: Some("grace".to_string()),
                    source: IdentificationSource::Voice,
                    confidence: None,
                },
            )
            .await
            .unwrap();
        let svc = ChatService::new(
            Arc::new(SetsAReminderFirst::default()),
            session_id.clone(),
            storage.clone(),
        );

        let cut = svc
            .stream_response_inner("how far is it".to_string(), Instant::now())
            .await
            .unwrap();
        assert_eq!(cut.tool_outcomes.len(), 1, "the call was seen to work");
        let request = svc.keep_request("how far is it", None).await;
        svc.keep_cut_turn(request, Some(cut), None).await;

        let next = svc
            .stream_response_inner("and by bus".to_string(), Instant::now())
            .await
            .unwrap();
        let mut request = svc.keep_request("and by bus", None).await;
        svc.persist_confirmed_turn(&mut request, &next.text, None, &next.tool_outcomes)
            .await
            .unwrap();

        let rows = storage.get_messages(&session_id).await.unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            assert!(storage.tool_outcomes_under(&row.id).await.is_empty());
        }
    }

    /// Its model never comes, so there is nothing to hand back and it is cancelled.
    struct NeverBegins;

    #[async_trait::async_trait]
    impl Agent for NeverBegins {
        async fn chat(
            &self,
            _request: AgentRequest,
        ) -> Result<crate::shared::domain::agent::AgentResponse> {
            unreachable!("the voice loop streams")
        }

        async fn chat_stream(
            &self,
            _request: AgentRequest,
        ) -> Result<futures::stream::BoxStream<'static, Result<AgentStreamEvent>>> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_reply_that_never_begins_is_cancelled_and_its_request_kept() {
        use crate::models::domain::message::Role;
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "never-begins".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(NeverBegins), session_id.clone(), storage.clone())
            .with_voice_input(Arc::new(ScriptedListenInput::new(["are you there"])))
            .with_voice_output(Arc::new(StopCountingSpeak::default()))
            .with_control(control.clone())
            .with_event_sink(steering_sink(&collector, move |event| {
                if is_state(event, WorkflowState::Thinking) {
                    let control = control.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        control.interrupt();
                    });
                }
            }));

        run_bounded(&svc).await.unwrap();

        assert_eq!(
            stored_rows(&storage, &session_id).await,
            vec![(Role::User, "are you there".into(), true)]
        );
    }

    /// Only a person's stop is marked on the request; one the pond's own stop dropped has to show
    /// up as left without a reply.
    #[tokio::test]
    async fn a_request_dropped_by_the_ponds_own_stop_is_not_marked_as_interrupted() {
        for (reason, marked) in [
            (StopReason::Shutdown, false),
            (StopReason::Requested, true),
            (StopReason::StdinEof, true),
        ] {
            let storage = Arc::new(InMemorySessionStorage::new());
            let session_id = "stopped-thinking".to_string();
            storage.create_session(session_id.clone()).await.unwrap();
            let control = VoiceControl::new();
            let collector = EventCollector::default();
            let svc = ChatService::new(Arc::new(NeverBegins), session_id.clone(), storage.clone())
                .with_voice_input(Arc::new(ScriptedListenInput::new(["are you there"])))
                .with_voice_output(Arc::new(StopCountingSpeak::default()))
                .with_control(control.clone())
                .with_event_sink(steering_sink(&collector, move |event| {
                    if is_state(event, WorkflowState::Thinking) {
                        let control = control.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                            control.stop(reason);
                        });
                    }
                }));

            run_bounded(&svc).await.unwrap();

            let rows = storage.get_messages(&session_id).await.unwrap();
            assert_eq!(rows.len(), 1, "{reason:?}");
            assert_eq!(rows[0].message.content, "are you there");
            let note = rows[0].note.clone().expect("it was spoken");
            assert_eq!(
                (note.spoken, note.interrupted),
                (true, marked),
                "{reason:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_request_stored_by_a_write_that_then_failed_is_not_stored_twice() {
        let storage = Arc::new(FailingAddStorage {
            inner: InMemorySessionStorage::new(),
            fails_once_after_storing: Some(std::sync::atomic::AtomicBool::new(false)),
        });
        let session_id = "half-written".to_string();
        storage.create_session(session_id.clone()).await.unwrap();
        let svc = ChatService::new(
            Arc::new(MockAgent::new()),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new(["is it raining"])))
        .with_voice_output(Arc::new(CapturingSpeak::default()));

        run_bounded(&svc).await.unwrap();

        let words: Vec<String> = storage
            .get_messages(&session_id)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.message.content)
            .collect();
        assert_eq!(words.len(), 2, "{words:?}");
        assert_eq!(words[0], "is it raining");
    }

    /// Counts `stop_speaking`; with `stop_at_turn_end`, stops the session as a turn finishes.
    #[derive(Default)]
    struct StopCountingSpeak {
        stops: std::sync::atomic::AtomicUsize,
        stop_at_turn_end: Option<VoiceControl>,
    }

    impl StopCountingSpeak {
        fn stops(&self) -> usize {
            self.stops.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl VoiceOutput for StopCountingSpeak {
        async fn speak(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn stop_speaking(&self) {
            self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // The last thing `stream_response_inner` does, with no await before the task returns.
        fn end_utterance(&self) {
            if let Some(control) = &self.stop_at_turn_end {
                control.stop(StopReason::Requested);
            }
        }
    }

    /// Interruptible; hears the wake word at once the first time, then never again.
    #[derive(Default)]
    struct WakesOnce {
        woken: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl StreamingWakeWordDetector for WakesOnce {
        async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
            if self.woken.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            Ok(WakeWordActivation {
                captured_audio: None,
                ..Default::default()
            })
        }
        fn supports_interruption(&self) -> bool {
            true
        }
    }

    struct NeverHears;

    #[async_trait::async_trait]
    impl VoiceInput for NeverHears {
        async fn listen(&self) -> Result<Option<String>> {
            std::future::pending().await
        }
    }

    /// Records every event, then hands it to `steer` to drive the loop from its own events.
    fn steering_sink(
        collector: &EventCollector,
        steer: impl Fn(&WorkflowEvent) + Send + Sync + 'static,
    ) -> WorkflowEventSink {
        let record = collector.sink();
        Arc::new(move |event: &WorkflowEvent| {
            record(event);
            steer(event);
        })
    }

    fn is_state(event: &WorkflowEvent, wanted: WorkflowState) -> bool {
        matches!(event, WorkflowEvent::StateChanged { state } if *state == wanted)
    }

    fn states_of(events: &[WorkflowEvent]) -> Vec<WorkflowState> {
        events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::StateChanged { state } => Some(*state),
                _ => None,
            })
            .collect()
    }

    fn exit_reasons(events: &[WorkflowEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|e| match e {
                WorkflowEvent::Exit { reason } => Some(reason.as_str()),
                _ => None,
            })
            .collect()
    }

    fn turn_completes(events: &[WorkflowEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::TurnComplete { .. }))
            .count()
    }

    async fn run_bounded(svc: &ChatService) -> Result<()> {
        tokio::time::timeout(std::time::Duration::from_secs(5), svc.run_loop())
            .await
            .expect("run_loop must end instead of hanging")
    }

    #[tokio::test]
    async fn an_interrupt_keeps_what_was_said_and_returns_to_the_wake_word() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-interrupt".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let output = Arc::new(StopCountingSpeak::default());
        let svc = ChatService::new(
            Arc::new(EndlessReplyAgent),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new(["tell me a long story"])))
        .with_voice_output(output.clone())
        .with_control(control.clone())
        .with_event_sink(steering_sink(&collector, move |event| {
            if is_state(event, WorkflowState::Speak) {
                control.apply(crate::shared::services::voice_control::ControlCommand::Interrupt);
            }
        }));

        // InstantActivation: the turn is not raced against a wake word, only against the shell.
        run_bounded(&svc).await.unwrap();

        assert_eq!(stored_rows(&storage, &session_id).await, cut_story());
        let events = collector.events.lock().unwrap().clone();
        assert_eq!(
            turn_completes(&events),
            0,
            "no turn_complete for an interrupted turn"
        );
        assert!(output.stops() >= 1, "the interrupt must stop speech");

        let states = states_of(&events);
        let speak = states
            .iter()
            .position(|s| *s == WorkflowState::Speak)
            .expect("the reply started speaking");
        assert_eq!(
            states.get(speak + 1),
            Some(&WorkflowState::Wait),
            "after an interrupt the loop waits for the wake word; got {states:?}"
        );
        assert_eq!(exit_reasons(&events), vec!["stdin_eof"]);
    }

    #[tokio::test]
    async fn an_interrupt_wins_while_the_wake_word_race_is_armed_and_a_stop_ends_the_wait() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-interrupt-race".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let output = Arc::new(StopCountingSpeak::default());
        let waits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let svc = ChatService::new(
            Arc::new(EndlessReplyAgent),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new(["tell me a long story"])))
        .with_voice_output(output.clone())
        .with_wake_word_detector(Arc::new(WakesOnce::default()))
        .with_control(control.clone())
        .with_event_sink(steering_sink(&collector, move |event| {
            if is_state(event, WorkflowState::Speak) {
                control.interrupt();
            }
            // The second Wait is the one after the interrupt; the detector never wakes again.
            if is_state(event, WorkflowState::Wait)
                && waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
            {
                control.stop(StopReason::Requested);
            }
        }));

        run_bounded(&svc).await.unwrap();

        assert_eq!(stored_rows(&storage, &session_id).await, cut_story());
        let events = collector.events.lock().unwrap().clone();
        assert_eq!(turn_completes(&events), 0);
        assert!(output.stops() >= 1, "the interrupt must stop speech");
        assert_eq!(exit_reasons(&events), vec!["stopped"]);
        assert_eq!(
            states_of(&events).last(),
            Some(&WorkflowState::Wait),
            "the stop must end the wake-word wait without listening"
        );
    }

    #[tokio::test]
    async fn a_stop_mid_turn_keeps_what_was_said_and_ends_the_loop() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-stop-mid-turn".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let output = Arc::new(StopCountingSpeak::default());
        let svc = ChatService::new(
            Arc::new(EndlessReplyAgent),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new([
            "tell me a long story",
            "more",
        ])))
        .with_voice_output(output.clone())
        .with_control(control.clone())
        .with_event_sink(steering_sink(&collector, move |event| {
            if is_state(event, WorkflowState::Speak) {
                control.apply(crate::shared::services::voice_control::ControlCommand::Stop);
            }
        }));

        run_bounded(&svc).await.unwrap();

        assert_eq!(stored_rows(&storage, &session_id).await, cut_story());
        let events = collector.events.lock().unwrap().clone();
        assert_eq!(turn_completes(&events), 0);
        assert!(output.stops() >= 1, "the stop must silence the reply");
        assert_eq!(exit_reasons(&events), vec!["stopped"]);
        assert!(
            matches!(events.last(), Some(WorkflowEvent::Exit { .. })),
            "nothing may follow the exit; got {:?}",
            events.last()
        );
    }

    #[tokio::test]
    async fn a_stop_while_listening_ends_the_loop() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-stop-listening".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(MockAgent::new()), session_id, storage)
            .with_voice_input(Arc::new(NeverHears))
            .with_voice_output(Arc::new(CapturingSpeak::default()))
            .with_control(control.clone())
            .with_event_sink(steering_sink(&collector, move |event| {
                if is_state(event, WorkflowState::Listen) {
                    control.stop(StopReason::StdinEof);
                }
            }));

        run_bounded(&svc).await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        assert_eq!(exit_reasons(&events), vec!["stdin_eof"]);
        assert_eq!(turn_completes(&events), 0);
    }

    #[tokio::test]
    async fn a_stop_requested_before_the_loop_opens_nothing() {
        struct MustNotWait;

        #[async_trait::async_trait]
        impl StreamingWakeWordDetector for MustNotWait {
            async fn wait_for_activation_with_audio(&self) -> Result<WakeWordActivation> {
                panic!("a stopped session must not open the microphone")
            }
        }

        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-stop-early".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        control.stop(StopReason::Requested);
        let collector = EventCollector::default();
        let svc = ChatService::new(Arc::new(MockAgent::new()), session_id, storage)
            .with_wake_word_detector(Arc::new(MustNotWait))
            .with_control(control)
            .with_event_sink(collector.sink());

        run_bounded(&svc).await.unwrap();

        let events = collector.events.lock().unwrap().clone();
        assert!(
            matches!(events.as_slice(), [WorkflowEvent::Exit { reason }] if reason == "stopped"),
            "only the exit may be emitted; got {events:?}"
        );
    }

    #[tokio::test]
    async fn an_interrupt_sent_while_idle_does_not_cut_the_next_turn() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-idle-interrupt".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        control.interrupt();
        let collector = EventCollector::default();
        let svc = ChatService::new(
            Arc::new(MockAgent::new()),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new(["hello there"])))
        .with_voice_output(Arc::new(CapturingSpeak::default()))
        .with_control(control)
        .with_event_sink(collector.sink());

        run_bounded(&svc).await.unwrap();

        assert_eq!(storage.get_messages(&session_id).await.unwrap().len(), 2);
        assert_eq!(turn_completes(&collector.events.lock().unwrap()), 1);
    }

    #[tokio::test]
    async fn a_turn_that_already_finished_is_persisted_before_a_stop_is_honoured() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let session_id = "shell-stop-after-turn".to_string();
        storage.create_session(session_id.clone()).await.unwrap();

        let control = VoiceControl::new();
        let collector = EventCollector::default();
        let output = Arc::new(StopCountingSpeak {
            stop_at_turn_end: Some(control.clone()),
            ..StopCountingSpeak::default()
        });
        let svc = ChatService::new(
            Arc::new(MockAgent::new()),
            session_id.clone(),
            storage.clone(),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new([
            "hello there",
            "unheard",
        ])))
        .with_voice_output(output.clone())
        .with_control(control)
        .with_event_sink(collector.sink());

        run_bounded(&svc).await.unwrap();

        assert_eq!(
            storage.get_messages(&session_id).await.unwrap().len(),
            2,
            "a reply that was fully spoken must be persisted, not abandoned"
        );
        let events = collector.events.lock().unwrap().clone();
        assert_eq!(turn_completes(&events), 1);
        assert_eq!(output.stops(), 0, "nothing was cut off");
        assert_eq!(exit_reasons(&events), vec!["stopped"]);
        let transcripts = events
            .iter()
            .filter(|e| matches!(e, WorkflowEvent::Transcript { .. }))
            .count();
        assert_eq!(
            transcripts, 1,
            "the stop must come before the next turn is heard"
        );
    }

    // ── Speaking first ────────────────────────────────────────────────────

    use crate::user_data::domain::settings::Settings;

    #[test]
    fn the_time_of_day_is_read_in_the_zone_named() {
        let at: chrono::DateTime<chrono::Utc> = "2026-10-14T20:30:00Z".parse().unwrap();
        assert_eq!(
            LocalTimeOfDay::in_zone("Africa/Nairobi", at),
            at_time(23, 30)
        );
        assert_eq!(LocalTimeOfDay::in_zone(" UTC ", at), at_time(20, 30));
        let here = at.with_timezone(&chrono::Local);
        assert_eq!(
            LocalTimeOfDay::in_zone("not a zone", at),
            at_time(
                chrono::Timelike::hour(&here),
                chrono::Timelike::minute(&here)
            )
        );
    }

    fn at_time(hour: u32, minute: u32) -> LocalTimeOfDay {
        LocalTimeOfDay::new(hour, minute).unwrap()
    }

    fn at(hour: u32, minute: u32) -> LocalTimeOfDay {
        LocalTimeOfDay::new(hour, minute).expect("a real clock face")
    }

    /// Speech switched on, quiet hours at their shipped default.
    fn speech_on() -> Settings {
        Settings {
            unprompted_speech_enabled: true,
            ..Default::default()
        }
    }

    fn liz() -> ProfileScope {
        ProfileScope::Owner("liz".to_string())
    }

    struct Utt {
        audience: ProfileScope,
        category: String,
        text: String,
        present: Vec<String>,
        now: LocalTimeOfDay,
        turn_in_flight: bool,
    }

    impl Utt {
        /// The case that should speak; each test below changes one thing.
        fn speakable() -> Self {
            Self {
                audience: liz(),
                category: "alert".into(),
                text: "The freezer has been above -15 for an hour.".into(),
                present: vec!["liz".into()],
                now: at(14, 30),
                turn_in_flight: false,
            }
        }
        fn as_utterance(&self) -> UnpromptedUtterance<'_> {
            UnpromptedUtterance {
                audience: &self.audience,
                category: &self.category,
                text: &self.text,
                present_members: &self.present,
                now: self.now,
                turn_in_flight: self.turn_in_flight,
            }
        }
    }

    fn decide(settings: Option<&Settings>, u: &Utt) -> UnpromptedSpeech {
        decide_unprompted_speech(settings, &u.as_utterance())
    }

    /// The vacuity control for every refusal test in this section.
    #[test]
    fn an_enabled_present_member_outside_quiet_hours_is_spoken_to() {
        assert_eq!(
            decide(Some(&speech_on()), &Utt::speakable()),
            UnpromptedSpeech::Spoken
        );
    }

    /// Asserts the refusal reason, not mere silence: quiet hours must be checked first.
    #[test]
    fn quiet_hours_refuse_before_anything_else_can_permit() {
        let mut spoke_outside = 0;
        let mut checked = 0;
        for category in ["alert", "info", "action_required"] {
            for audience in [liz(), ProfileScope::Household, ProfileScope::Guest] {
                for present in [vec![], vec!["liz".to_string()]] {
                    for turn_in_flight in [false, true] {
                        for enabled in [false, true] {
                            let settings = Settings {
                                unprompted_speech_enabled: enabled,
                                unprompted_speech_categories: "alert,info,action_required".into(),
                                ..Default::default()
                            };
                            let mut u = Utt::speakable();
                            u.audience = audience.clone();
                            u.category = category.into();
                            u.present = present.clone();
                            u.turn_in_flight = turn_in_flight;

                            // 02:00 is inside the shipped 22:00-07:00 window.
                            u.now = at(2, 0);
                            checked += 1;
                            assert_eq!(
                                decide(Some(&settings), &u),
                                UnpromptedSpeech::Refused(SpeechRefusal::QuietHours),
                                "inside quiet hours nothing may permit speech, and the reason \
                                 must be the window itself: category={category} \
                                 audience={audience:?} present={present:?} \
                                 turn_in_flight={turn_in_flight} enabled={enabled}"
                            );

                            // Vacuity control: some of these must speak by day.
                            u.now = at(14, 30);
                            if decide(Some(&settings), &u) == UnpromptedSpeech::Spoken {
                                spoke_outside += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(checked, 72, "the sweep must cover the whole matrix");
        assert!(
            spoke_outside > 0,
            "vacuity control: no combination in this matrix speaks even outside quiet hours, so \
             the assertions above hold for some other reason"
        );
    }

    /// The default is silent today too, but it may change; an unreadable store is never consent.
    #[test]
    fn an_unreadable_settings_read_is_silence_rather_than_a_default() {
        assert_eq!(
            decide(None, &Utt::speakable()),
            UnpromptedSpeech::Refused(SpeechRefusal::SettingsUnreadable)
        );
    }

    #[test]
    fn the_pond_says_nothing_until_a_household_switches_it_on() {
        assert_eq!(
            decide(Some(&Settings::default()), &Utt::speakable()),
            UnpromptedSpeech::Refused(SpeechRefusal::NotEnabled),
            "the shipped default is off, so a pond that upgrades into this release is quiet"
        );
    }

    /// Speaking to `Household` is addressed to nobody and heard by everybody.
    #[test]
    fn only_a_named_member_is_ever_spoken_to() {
        for (audience, expected) in [
            (ProfileScope::Guest, SpeechRefusal::GuestSession),
            (
                ProfileScope::Household,
                SpeechRefusal::NotAddressedToAMember,
            ),
        ] {
            let mut u = Utt::speakable();
            u.audience = audience.clone();
            assert_eq!(
                decide(Some(&speech_on()), &u),
                UnpromptedSpeech::Refused(expected),
                "{audience:?} is not somebody to speak to"
            );
        }
    }

    #[test]
    fn a_member_the_pond_cannot_see_is_not_spoken_to() {
        for present in [vec![], vec!["jerry".to_string()]] {
            let mut u = Utt::speakable();
            u.present = present.clone();
            assert_eq!(
                decide(Some(&speech_on()), &u),
                UnpromptedSpeech::Refused(SpeechRefusal::MemberNotPresent),
                "presence {present:?} does not include the member this was for"
            );
        }
    }

    #[test]
    fn nothing_is_said_over_the_top_of_a_turn_in_flight() {
        let mut u = Utt::speakable();
        u.turn_in_flight = true;
        assert_eq!(
            decide(Some(&speech_on()), &u),
            UnpromptedSpeech::Refused(SpeechRefusal::MidConversation)
        );
    }

    /// The shipped list is `alert` alone.
    #[test]
    fn a_category_the_household_did_not_enable_is_not_spoken() {
        for category in ["info", "action_required", "", "  ", "ALERTS"] {
            let mut u = Utt::speakable();
            u.category = category.into();
            assert_eq!(
                decide(Some(&speech_on()), &u),
                UnpromptedSpeech::Refused(SpeechRefusal::CategoryNotEnabled),
                "category {category:?} is not in the shipped list"
            );
        }
        // Case and surrounding space are not a different category.
        let mut u = Utt::speakable();
        u.category = " Alert ".into();
        assert_eq!(decide(Some(&speech_on()), &u), UnpromptedSpeech::Spoken);
    }

    /// Deliberately the opposite of `in_time_window`'s `false`: here false would mean speaking.
    #[test]
    fn quiet_hours_that_cannot_be_read_mean_quiet_rather_than_no_window() {
        for (start, end) in [
            ("sunset", "07:00"),
            ("22:00", "dawn"),
            ("", ""),
            ("25:00", "07:00"),
            ("22:00", "07:61"),
            ("10pm", "7am"),
        ] {
            let settings = Settings {
                unprompted_speech_enabled: true,
                quiet_hours_start: start.into(),
                quiet_hours_end: end.into(),
                ..Default::default()
            };
            assert_eq!(
                decide(Some(&settings), &Utt::speakable()),
                UnpromptedSpeech::Refused(SpeechRefusal::QuietHoursUnreadable),
                "quiet hours {start:?}..{end:?} are unreadable, so the pond stays quiet"
            );
        }
    }

    #[test]
    fn equal_quiet_bounds_are_quiet_all_day_rather_than_never() {
        let settings = Settings {
            unprompted_speech_enabled: true,
            quiet_hours_start: "00:00".into(),
            quiet_hours_end: "00:00".into(),
            ..Default::default()
        };
        for hour in [0, 6, 12, 18, 23] {
            let mut u = Utt::speakable();
            u.now = at(hour, 0);
            assert_eq!(
                decide(Some(&settings), &u),
                UnpromptedSpeech::Refused(SpeechRefusal::QuietHours),
                "{hour}:00 with equal bounds"
            );
        }
    }

    #[test]
    fn the_quiet_window_wraps_midnight_and_its_edges_are_half_open() {
        let quiet_at = |h: u32, m: u32| {
            quiet_hours_cover("22:00", "07:00", at(h, m)).expect("well-formed bounds")
        };
        assert!(quiet_at(22, 0), "the window includes its start");
        assert!(quiet_at(23, 59));
        assert!(quiet_at(0, 0), "and carries across midnight");
        assert!(quiet_at(6, 59));
        assert!(!quiet_at(7, 0), "and excludes its end");
        assert!(!quiet_at(14, 30));
        assert!(!quiet_at(21, 59));

        // A window that does not wrap is read the same way round.
        let daytime = |h: u32| quiet_hours_cover("09:00", "17:00", at(h, 0)).unwrap();
        assert!(!daytime(8));
        assert!(daytime(9));
        assert!(daytime(16));
        assert!(!daytime(17));
    }

    /// `%H` accepts unpadded hours; compared as stored text, these would read as never quiet.
    #[test]
    fn two_spellings_of_one_time_are_still_a_zero_length_window() {
        for (start, end) in [
            ("9:00", "09:00"),
            ("09:00", "9:00"),
            ("22:00", "22:0"),
            ("07:05", "7:5"),
        ] {
            let settings = Settings {
                unprompted_speech_enabled: true,
                quiet_hours_start: start.into(),
                quiet_hours_end: end.into(),
                ..Default::default()
            };
            for hour in [0, 9, 14, 22] {
                let mut u = Utt::speakable();
                u.now = at(hour, 30);
                assert_eq!(
                    decide(Some(&settings), &u),
                    UnpromptedSpeech::Refused(SpeechRefusal::QuietHours),
                    "{start:?}..{end:?} is the same instant twice, so it is the zero-length \
                     window `equal_quiet_bounds_are_quiet_all_day_rather_than_never` pins -- \
                     but compared as TEXT it reads as a window that never covers anything, and \
                     the pond talks at {hour}:30 in a house that asked it not to"
                );
            }
        }
    }

    /// Vacuity control for the test above: unpadded, distinct bounds still form a window.
    #[test]
    fn an_unpadded_bound_is_still_read_as_the_time_it_names() {
        assert_eq!(quiet_hours_cover("9:00", "17:00", at(8, 59)), Some(false));
        assert_eq!(quiet_hours_cover("9:00", "17:00", at(9, 0)), Some(true));
        assert_eq!(quiet_hours_cover("9:00", "17:00", at(16, 59)), Some(true));
        assert_eq!(quiet_hours_cover("9:00", "17:00", at(17, 0)), Some(false));
    }

    #[test]
    fn a_time_of_day_off_the_clock_face_cannot_be_constructed() {
        assert!(LocalTimeOfDay::new(24, 0).is_none());
        assert!(LocalTimeOfDay::new(0, 60).is_none());
        assert_eq!(at(23, 59).minutes(), 23 * 60 + 59);
        // Vacuity control: the edges are accepted.
        assert!(LocalTimeOfDay::new(23, 59).is_some());
        assert!(LocalTimeOfDay::new(0, 0).is_some());
    }

    #[test]
    fn every_speech_refusal_has_its_own_log_label() {
        let labels = [
            SpeechRefusal::SettingsUnreadable.as_str(),
            SpeechRefusal::NotEnabled.as_str(),
            SpeechRefusal::QuietHours.as_str(),
            SpeechRefusal::QuietHoursUnreadable.as_str(),
            SpeechRefusal::CategoryNotEnabled.as_str(),
            SpeechRefusal::MidConversation.as_str(),
            SpeechRefusal::GuestSession.as_str(),
            SpeechRefusal::NotAddressedToAMember.as_str(),
            SpeechRefusal::MemberNotPresent.as_str(),
            SpeechRefusal::NothingToSay.as_str(),
        ];
        let unique: std::collections::BTreeSet<&str> = labels.iter().copied().collect();
        assert_eq!(
            unique.len(),
            labels.len(),
            "two refusals sharing a label make two different failures indistinguishable in the \
             one place anybody looks: {labels:?}"
        );
    }

    /// Drives the real `ChatService`, so it fails if `speak_unprompted` speaks before deciding.
    #[tokio::test]
    async fn no_refusal_ever_reaches_the_speaker_and_the_allowed_case_does() {
        async fn service_with(output: Arc<CapturingSpeak>) -> ChatService {
            let agent = Arc::new(MockAgent::new());
            let storage = Arc::new(InMemorySessionStorage::new());
            storage.create_session("s1".to_string()).await.unwrap();
            ChatService::new(agent, "s1".to_string(), storage).with_voice_output(output)
        }

        let night = Settings {
            unprompted_speech_enabled: true,
            quiet_hours_start: "22:00".into(),
            quiet_hours_end: "07:00".into(),
            ..Default::default()
        };
        let broken_window = Settings {
            unprompted_speech_enabled: true,
            quiet_hours_start: "sunset".into(),
            ..Default::default()
        };

        // Every refusal shape, each built as the speakable case minus one thing.
        let mut guest = Utt::speakable();
        guest.audience = ProfileScope::Guest;
        let mut household = Utt::speakable();
        household.audience = ProfileScope::Household;
        let mut absent = Utt::speakable();
        absent.present = vec![];
        let mut mid_turn = Utt::speakable();
        mid_turn.turn_in_flight = true;
        let mut wrong_category = Utt::speakable();
        wrong_category.category = "info".into();
        let mut at_night = Utt::speakable();
        at_night.now = at(2, 0);
        let mut silent = Utt::speakable();
        silent.text = "   ".into();

        let plain = Utt::speakable();
        let off = Settings::default();
        let cases: Vec<(&str, Option<&Settings>, &Utt)> = vec![
            ("settings unreadable", None, &plain),
            ("not enabled", Some(&off), &plain),
            ("quiet hours", Some(&night), &at_night),
            ("quiet hours unreadable", Some(&broken_window), &plain),
            ("category", Some(&night), &wrong_category),
            ("mid conversation", Some(&night), &mid_turn),
            ("guest", Some(&night), &guest),
            ("household", Some(&night), &household),
            ("absent", Some(&night), &absent),
            ("nothing to say", Some(&night), &silent),
        ];

        for (name, settings, utt) in cases {
            let output = Arc::new(CapturingSpeak::default());
            let service = service_with(output.clone()).await;
            let decision = service
                .speak_unprompted(settings, &utt.as_utterance())
                .await;
            assert!(
                matches!(decision, UnpromptedSpeech::Refused(_)),
                "{name} must be refused, got {decision:?}"
            );
            assert!(
                output.spoken.lock().unwrap().is_empty(),
                "{name} reached the speaker: {:?}",
                output.spoken.lock().unwrap()
            );
        }

        // Vacuity control: the allowed case does reach the speaker.
        let output = Arc::new(CapturingSpeak::default());
        let service = service_with(output.clone()).await;
        let allowed = Utt::speakable();
        assert_eq!(
            service
                .speak_unprompted(Some(&night), &allowed.as_utterance())
                .await,
            UnpromptedSpeech::Spoken
        );
        assert_eq!(*output.spoken.lock().unwrap(), vec![allowed.text.clone()]);
    }

    async fn members(
        count: usize,
    ) -> Arc<dyn crate::user_data::ports::profile::ProfileRepository + Send + Sync> {
        use crate::user_data::ports::profile::ProfileRepository as _;
        let profiles =
            Arc::new(crate::user_data::mocks::mock_profile::MockProfileRepository::new());
        for i in 0..count {
            profiles
                .create(crate::user_data::domain::profile::CreateProfileRequest {
                    display_name: format!("member {i}"),
                    avatar_emoji: "duck".into(),
                })
                .await
                .unwrap();
        }
        profiles
    }

    #[tokio::test]
    async fn a_voice_nobody_recognises_is_a_guest_once_two_members_live_here() {
        assert_eq!(
            unrecognised_voice_scope(Some(members(1).await))().await,
            ProfileScope::Household,
            "a pond of one: refusing would forget its only member"
        );
        assert_eq!(
            unrecognised_voice_scope(Some(members(2).await))().await,
            ProfileScope::Guest
        );
        assert_eq!(
            unrecognised_voice_scope(None)().await,
            ProfileScope::Guest,
            "members that cannot be counted narrow"
        );
    }

    #[tokio::test]
    async fn an_unrecognised_voice_turn_runs_at_the_rooms_rule_not_the_loops_scope() {
        let agent = Arc::new(MockAgent::new());
        let svc = ChatService::new(
            agent.clone(),
            "room".into(),
            Arc::new(InMemorySessionStorage::new()),
        )
        .with_voice_input(Arc::new(ScriptedListenInput::new([
            "what does amina like?",
        ])))
        .with_voice_output(Arc::new(CapturingSpeak::default()))
        .with_unrecognised_scope(unrecognised_voice_scope(Some(members(2).await)));

        run_bounded(&svc).await.unwrap();

        assert_eq!(
            agent.last_request().unwrap().profile_scope,
            ProfileScope::Guest,
            "the loop's own scope is Household, which reads every member's memories"
        );
    }
}
