//! Scheduler executors; `DeferredExecutor` lets the scheduler exist before the agent does.

use anyhow::{bail, Result};
use async_trait::async_trait;
use pond_audio_out::Announcer;
use pond_core::mcp::ports::notification::{
    MemberDelivery, MemberNotifier, Notification, OpenScreen,
};
use pond_core::models::ports::agent::Agent;
use pond_core::models::ports::voice_output::VoiceOutput;
use pond_core::shared::domain::agent::AgentRequest;
use pond_core::shared::domain::turn_failure::TurnFailure;
use pond_core::user_data::domain::profile::ProfileScope;
use pond_core::user_data::domain::schedule::{
    routine_cannot_run, ActionsFailed, TaskKind, TriggerAction, TriggerSource, TriggerSourceKind,
};
use pond_core::user_data::domain::session::{IdentificationSource, SessionIdentity};
use pond_core::user_data::ports::device_control::DeviceControlPort;
use pond_core::user_data::ports::device_registry::DeviceRegistry;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::ports::schedule_execution::ScheduleExecutor;
use pond_core::user_data::ports::scheduler::SchedulerPort;
use pond_core::user_data::ports::session_storage::SessionStorage;
use pond_core::user_data::ports::settings::SettingsRepository;
use pond_core::user_data::services::identity_resolution;
use pond_core::user_data::services::run_say::{held_to_a_guest, say_of, RunSay};
use std::sync::Arc;
use tokio::sync::{OnceCell, Semaphore};

/// Makes a private reminder's conversation its member's, so nobody else reads it and its tools act
/// for them. A failure is logged and the reminder still runs: it may be for someone's medicine.
async fn keep_to_member(sessions: &dyn SessionStorage, session_id: &str, profile_id: &str) {
    let theirs = SessionIdentity {
        profile_id: Some(profile_id.to_string()),
        source: IdentificationSource::Explicit,
        confidence: None,
    };
    if let Err(error) = sessions.set_session_identity(session_id, &theirs).await {
        tracing::warn!(%error, session_id, "could not record whose private reminder ran");
    }
}

/// Puts older private reminders right as the pond starts. One whose member was deleted runs for
/// nobody and nobody may remove it, so it goes; the runs of the others become their member's. If
/// the members or schedules can't be read, nothing is touched.
pub async fn settle_private_reminders(
    scheduler: &dyn SchedulerPort,
    profiles: &dyn ProfileRepository,
    sessions: &dyn SessionStorage,
) {
    let (members, tasks) = match (profiles.list().await, scheduler.list_tasks().await) {
        (Ok(members), Ok(tasks)) => (members, tasks),
        (members, tasks) => {
            tracing::warn!(
                members = ?members.err(),
                schedules = ?tasks.err(),
                "could not check the private reminders"
            );
            return;
        }
    };
    let mut kept: Vec<(String, &str)> = Vec::new();
    for task in &tasks {
        let Some(member) = task.kind.member() else {
            continue;
        };
        if members.iter().any(|m| m.id == member) {
            kept.push((format!("sched-{}-", task.id), member));
            continue;
        }
        match scheduler.delete_task(&task.id).await {
            Ok(()) => tracing::info!(
                kind = "orphaned_reminder_removed",
                schedule_id = %task.id,
                "removed a private reminder whose member was deleted"
            ),
            Err(error) => tracing::warn!(
                %error,
                schedule_id = %task.id,
                "could not remove a private reminder whose member was deleted"
            ),
        }
    }
    if kept.is_empty() {
        return;
    }
    let runs = match sessions.list_sessions().await {
        Ok(runs) => runs,
        Err(error) => {
            tracing::warn!(%error, "could not read the conversations of private reminders");
            return;
        }
    };
    for run in runs.iter().filter(|run| run.profile_id.is_none()) {
        if let Some((_, member)) = kept.iter().find(|(prefix, _)| run.id.starts_with(prefix)) {
            keep_to_member(sessions, &run.id, member).await;
        }
    }
}

/// What a household schedule's run may read and do.
#[derive(Clone)]
struct RunReach {
    scope: ProfileScope,
    /// Held to a guest's: a guest made it, or nobody can say who did.
    for_a_guest: bool,
}

impl RunReach {
    fn a_guests() -> Self {
        Self {
            scope: ProfileScope::Guest,
            for_a_guest: true,
        }
    }
}

// ── AgentScheduleExecutor ────────────────────────────────────────────────────

/// Runs scheduled tasks: an agent prompt, a webhook, or a sensor rule's list of actions.
pub struct AgentScheduleExecutor {
    agent: Arc<dyn Agent>,
    session_storage: Arc<dyn SessionStorage>,
    http_client: reqwest::Client,
    /// Actuation seam for rule actions. `None` → device actions report failure.
    device_control: Option<Arc<dyn DeviceControlPort>>,
    /// Names devices in a run's result and its notification; ids without it.
    device_registry: Option<Arc<dyn DeviceRegistry + Send + Sync>>,
    /// Limit concurrent scheduled runs to avoid starving interactive chat.
    semaphore: Semaphore,
    /// Speaks a finished `AgentPrompt` response, gated by `speakable_now`; `None` without TTS.
    announcer: Option<Announcer>,
    settings_repo: Option<Arc<dyn SettingsRepository>>,
    /// Counted each run: a household schedule has no owner, so its scope is a turn nobody
    /// identifies. Also names the member a reminder is for, when it is said aloud.
    profiles: Option<Arc<dyn ProfileRepository + Send + Sync>>,
    /// Read each run for who made it, whose run may do no more than they may.
    schedules: Option<Arc<dyn SchedulerPort>>,
    /// Read when a reminder fires: delivery is installed after the scheduler starts.
    member_notifier: fn() -> Option<Arc<dyn MemberNotifier>>,
}

impl AgentScheduleExecutor {
    pub fn new(
        agent: Arc<dyn Agent>,
        session_storage: Arc<dyn SessionStorage>,
        device_control: Option<Arc<dyn DeviceControlPort>>,
        max_concurrent: u32,
        voice_output: Option<Arc<dyn VoiceOutput>>,
        settings_repo: Option<Arc<dyn SettingsRepository>>,
    ) -> Self {
        Self {
            agent,
            session_storage,
            http_client: pond_net::client(),
            device_control,
            device_registry: None,
            semaphore: Semaphore::new(max_concurrent.max(1) as usize),
            announcer: voice_output.map(Announcer::new),
            settings_repo,
            profiles: None,
            schedules: None,
            member_notifier: || None,
        }
    }

    pub fn with_profiles(mut self, profiles: Arc<dyn ProfileRepository + Send + Sync>) -> Self {
        self.profiles = Some(profiles);
        self
    }

    pub fn with_schedules(mut self, schedules: Arc<dyn SchedulerPort>) -> Self {
        self.schedules = Some(schedules);
        self
    }

    /// A household schedule has no owner: on a pond of two members a run must not read either's
    /// memories. In a home of one nobody else is there to be told apart from, which would hand its
    /// member's own things to a run a guest left behind.
    async fn run_reach(&self, task_id: &str) -> RunReach {
        let members = self.profiles.as_deref();
        if let Some(schedules) = &self.schedules {
            match schedules.list_tasks().await {
                Ok(tasks) => match tasks.iter().find(|task| task.id == task_id) {
                    Some(task) => {
                        if let RunSay::Guests { .. } = say_of(task, members).await {
                            return RunReach::a_guests();
                        }
                    }
                    None => {
                        tracing::warn!(task_id = %task_id, "[scheduler] this task was deleted before it ran; running it as nobody's");
                        return RunReach::a_guests();
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, task_id = %task_id, "[scheduler] could not read who made this task; running it as nobody's");
                    return RunReach::a_guests();
                }
            }
        }
        RunReach {
            scope: identity_resolution::scope_without_evidence(members).await,
            for_a_guest: false,
        }
    }

    pub fn with_device_registry(mut self, registry: Arc<dyn DeviceRegistry + Send + Sync>) -> Self {
        self.device_registry = Some(registry);
        self
    }

    /// Deliver members' reminders to their own phones; without this they fail undelivered.
    pub fn with_member_delivery(
        mut self,
        member_notifier: fn() -> Option<Arc<dyn MemberNotifier>>,
    ) -> Self {
        self.member_notifier = member_notifier;
        self
    }

    /// Whether a scheduled task may speak now; logs why not.
    async fn may_speak(&self, task_id: &str) -> bool {
        let (Some(_), Some(repo)) = (&self.announcer, &self.settings_repo) else {
            return false;
        };
        match repo.get().await {
            Ok(settings) if Self::speakable_now(&settings) => true,
            Ok(_) => {
                tracing::debug!(
                    "[scheduler] task {task_id}: not speaking (consent off or quiet hours)"
                );
                false
            }
            Err(e) => {
                tracing::warn!(
                    "[scheduler] task {task_id}: could not read settings, staying silent: {e}"
                );
                false
            }
        }
    }

    /// A device as people know it: its name, or its id when it has none or the registry is down.
    async fn device_name(&self, device_id: &str) -> String {
        let Some(registry) = &self.device_registry else {
            return device_id.to_string();
        };
        match registry.get_device(device_id).await {
            Ok(Some(device)) if !device.name.trim().is_empty() => device.name,
            Ok(_) => device_id.to_string(),
            Err(e) => {
                tracing::debug!(error = %e, "[scheduler] device name unavailable; using its id");
                device_id.to_string()
            }
        }
    }

    /// Checks quiet hours and `unprompted_speech_enabled` only; not `speak_unprompted`'s
    /// presence gate, so nothing checks who is in the room. Quiet hours are the household's, so
    /// they are read in its time zone, the one schedules fire in unless they name another, not in
    /// the machine's, which on a headless pond is often UTC.
    fn speakable_now(settings: &pond_core::user_data::domain::settings::Settings) -> bool {
        if !settings.unprompted_speech_enabled {
            return false;
        }
        let now = pond_core::shared::services::chat::LocalTimeOfDay::in_zone(
            &settings.timezone,
            chrono::Utc::now(),
        );
        !quiet_hours_cover_now(
            &settings.quiet_hours_start,
            &settings.quiet_hours_end,
            u32::from(now.minutes() / 60),
            u32::from(now.minutes() % 60),
        )
    }

    /// Prompt the agent in an ephemeral session; the caller (`execute`) holds the semaphore.
    ///
    /// A run whose turn ended with no answer is run once more, in a fresh session. On the Jetson
    /// the Daily Brief's first call now and then spent itself planning, and the same prompt
    /// answered in full a few minutes later; failing the run left the household with no brief.
    async fn run_agent_prompt(&self, task_id: &str, prompt: &str) -> Result<String> {
        // Read once, so that both tries have one reach if the task is deleted between them.
        let reach = self.run_reach(task_id).await;
        match self.prompt_once(task_id, prompt, reach.clone(), 1).await {
            Err(e) if Self::worth_retrying(&e) => {
                tracing::warn!(
                    kind = "schedule_retry",
                    task_id = %task_id,
                    error = %e,
                    "[scheduler] task {task_id} ended without an answer; running it once more"
                );
                self.prompt_once(task_id, prompt, reach, 2).await
            }
            outcome => outcome,
        }
    }

    /// Whether a failed run is retried: only a turn that ended without an answer, which the same
    /// prompt often answers on a second try. A model that could not start, or an engine fault,
    /// would only fail again.
    fn worth_retrying(error: &anyhow::Error) -> bool {
        matches!(
            error.downcast_ref::<TurnFailure>(),
            Some(TurnFailure::NoReply | TurnFailure::NoReplyAfterTools)
        )
    }

    /// A fresh pond-authored session for one run of `task_id`; `attempt` counts from 1.
    async fn run_session(&self, task_id: &str, attempt: u32) -> String {
        let session_id = format!(
            "sched-{}-{}{}",
            task_id,
            chrono::Utc::now().timestamp(),
            if attempt > 1 {
                format!("-{attempt}")
            } else {
                String::new()
            }
        );
        let _ = self
            .session_storage
            .create_session(session_id.clone())
            .await;
        let _ = self
            .session_storage
            .mark_surface(
                &session_id,
                pond_core::user_data::domain::session::SessionSurface::Schedule,
                None,
            )
            .await;
        session_id
    }

    /// One attempt at a run, in its own session; `attempt` counts from 1.
    async fn prompt_once(
        &self,
        task_id: &str,
        prompt: &str,
        reach: RunReach,
        attempt: u32,
    ) -> Result<String> {
        let session_id = self.run_session(task_id, attempt).await;
        let should_speak = self.may_speak(task_id).await;

        let request = AgentRequest {
            message: prompt.to_string(),
            session_id,
            model_role: "task".to_string(),
            images: vec![],
            audio: Vec::new(),
            voice_mode: should_speak,
            canvas_mode: false,
            profile_scope: reach.scope,
            // Nobody is in the room for a scheduled task.
            profile_context: None,
            tool_group_allowlist: None,
            warmup: false,
            suggestion_context: None,
            deep_research_task: None,
            deep_research_clarify: None,
            interview: None,
            device_place: None,
            device_locked: false,
            unattended: true,
            from_visitor: reach.for_a_guest,
            unknown_follow_up: false,
        };

        tracing::info!(
            "[scheduler] executing prompt for task {task_id} (speak={should_speak}, attempt={attempt})"
        );

        // A run that speaks goes through `chat` too, and is spoken only once it has an answer.
        // Streaming the tokens into the speaker spoke goose's "Ran into this error: ..." prose
        // aloud and recorded it, or an empty reply, as a completed run (the Orin's Daily Brief,
        // 2026-10-29 to 2026-11-02): only `chat` checks the turn's provider failure and its text.
        // The tool calls take most of a run, so the first word comes only seconds later.
        //
        // An engine failure is an `Err` from the adapter, never reply text, so the run is failed.
        // The scheduler stores the error's text as the run's, which the household reads. A
        // `TurnFailure`'s text is its plain sentence; the adapter logged the engine's detail.
        let response = match self.agent.chat(request).await {
            Ok(response) => response,
            Err(e) => {
                let failure = e.downcast_ref::<TurnFailure>().copied();
                tracing::warn!(
                    kind = "schedule_prompt_failed",
                    task_id = %task_id,
                    attempt,
                    failure = ?failure,
                    error = %e,
                    "[scheduler] task {task_id} failed"
                );
                return Err(e);
            }
        };
        tracing::info!(
            kind = "schedule_prompt_completed",
            task_id = %task_id,
            chars = response.text.len(),
            "[scheduler] task {task_id} completed ({} chars)",
            response.text.len()
        );

        if should_speak {
            if let Some(announcer) = &self.announcer {
                tracing::info!("[scheduler] task {task_id}: speaking response aloud");
                if let Err(e) = announcer.speak_text(&response.text).await {
                    tracing::warn!("[scheduler] task {task_id}: TTS failed: {e}");
                }
            }
        }

        Ok(response.text)
    }

    /// Run a member's reminder as them and send the reply to their own phones. Aloud, and in the
    /// run's result, which the household can read, it says only who it was for and where it went.
    async fn run_member_reminder(
        &self,
        task_id: &str,
        profile_id: &str,
        prompt: &str,
    ) -> Result<String> {
        let session_id = self.run_session(task_id, 1).await;
        keep_to_member(self.session_storage.as_ref(), &session_id, profile_id).await;
        // It runs as them, whom the engine knows, so only this keeps a guest's own reminder from
        // reading the cameras and sensors their chat may not.
        let for_a_guest = held_to_a_guest(profile_id, self.profiles.as_deref()).await;
        let reply = self
            .agent
            .chat(AgentRequest {
                message: prompt.to_string(),
                session_id,
                model_role: "task".to_string(),
                images: vec![],
                audio: Vec::new(),
                voice_mode: false,
                canvas_mode: false,
                profile_scope: ProfileScope::Owner(profile_id.to_string()),
                profile_context: None,
                tool_group_allowlist: None,
                warmup: false,
                suggestion_context: None,
                deep_research_task: None,
                deep_research_clarify: None,
                interview: None,
                device_place: None,
                device_locked: false,
                unattended: true,
                from_visitor: for_a_guest,
                unknown_follow_up: false,
            })
            .await?;
        let delivery = match (self.member_notifier)() {
            Some(notifier) => {
                let notification = Notification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: profile_id.to_string(),
                    category: "action_required".to_string(),
                    title: "Reminder".to_string(),
                    body: reply.text,
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    data: None,
                };
                notifier.notify_member(profile_id, notification).await
            }
            None => MemberDelivery::Failed("member delivery is not set up".to_string()),
        };

        let name = self.member_name(profile_id).await;
        if self.may_speak(task_id).await {
            if let Some(announcer) = &self.announcer {
                let line = reminder_announcement(name.as_deref(), &delivery);
                if let Err(e) = announcer.speak_text(&line).await {
                    tracing::warn!("[scheduler] task {task_id}: TTS failed: {e}");
                }
            }
        }
        reminder_outcome(name.as_deref().unwrap_or("its member"), delivery)
    }

    /// What the member is called aloud: their preferred name, else their display name.
    async fn member_name(&self, profile_id: &str) -> Option<String> {
        let profile = self.profiles.as_ref()?.get(profile_id).await.ok()??;
        profile
            .preferences
            .get("preferred_name")
            .map(|n| n.trim())
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| Some(profile.display_name.trim().to_string()))
            .filter(|n| !n.is_empty())
    }

    /// Run one action of a rule or a routine, returning a short outcome summary. `opens` is where
    /// a press on its notice leads, when the action is a notice.
    async fn run_trigger_action(
        &self,
        task_id: &str,
        action: &TriggerAction,
        opens: &OpenScreen,
    ) -> Result<String> {
        match action {
            TriggerAction::AgentPrompt { prompt } => self.run_agent_prompt(task_id, prompt).await,
            TriggerAction::DevicePower { device_id, on } => match &self.device_control {
                Some(dc) => {
                    dc.set_power(device_id, *on).await?;
                    Ok(format!(
                        "{} switched {}",
                        self.device_name(device_id).await,
                        if *on { "on" } else { "off" }
                    ))
                }
                None => bail!("device control not available"),
            },
            TriggerAction::Notify { title, body } => {
                // Process-global, set at startup before any rule can fire.
                match pond_mcp_server::notification_sender() {
                    Some(sender) => {
                        let n = Notification {
                            id: uuid::Uuid::new_v4().to_string(),
                            target: "broadcast".to_string(),
                            category: "alert".to_string(),
                            title: title.clone(),
                            body: body.clone(),
                            timestamp: chrono::Utc::now().to_rfc3339(),
                            data: Some(opens.data()),
                        };
                        sender.broadcast(n).await?;
                        Ok(format!("notified: {title}"))
                    }
                    None => bail!("notification sender not available"),
                }
            }
        }
    }

    /// What an action acts on, to name it when it fails.
    async fn action_target(&self, action: &TriggerAction) -> String {
        match action {
            TriggerAction::DevicePower { device_id, .. } => self.device_name(device_id).await,
            TriggerAction::Notify { .. } => "the notification".to_string(),
            TriggerAction::AgentPrompt { .. } => "the assistant".to_string(),
        }
    }

    /// Run every action of a routine, even after one fails: a dead plug must not leave the
    /// lights off. Fails if any action failed, naming those.
    async fn run_routine(&self, task_id: &str, actions: &[TriggerAction]) -> Result<String> {
        if let Some(why) = routine_cannot_run(actions) {
            bail!("task {task_id}: {why}");
        }
        let mut outcomes = Vec::with_capacity(actions.len());
        let mut failed = Vec::new();
        let opens = OpenScreen::ScheduleDetail {
            schedule_id: task_id.to_string(),
        };
        for action in actions {
            match self.run_trigger_action(task_id, action, &opens).await {
                Ok(outcome) => outcomes.push(outcome),
                Err(e) => {
                    tracing::warn!("[routine] task {task_id} action failed: {e}");
                    let what = self.action_target(action).await;
                    outcomes.push(format!("{what} failed: {e}"));
                    failed.push(what);
                }
            }
        }
        let outcomes = outcomes.join(" · ");
        if failed.is_empty() {
            return Ok(outcomes);
        }
        Err(ActionsFailed {
            error: format!("did not run: {}", failed.join(", ")),
            outcomes,
        }
        .into())
    }
}

#[async_trait]
impl ScheduleExecutor for AgentScheduleExecutor {
    async fn execute(&self, task_id: &str, kind: &TaskKind) -> Result<String> {
        let _permit = self.semaphore.acquire().await?;

        match kind {
            TaskKind::AgentPrompt { prompt } => self.run_agent_prompt(task_id, prompt).await,
            TaskKind::Routine { actions } => self.run_routine(task_id, actions).await,
            TaskKind::MemberReminder { profile_id, prompt } => {
                self.run_member_reminder(task_id, profile_id, prompt).await
            }
            TaskKind::Webhook { webhook_url } => {
                tracing::info!("[scheduler] firing webhook for task {task_id}: {webhook_url}");
                // A user-typed URL is the most direct exfiltration path: `begin` gates it and
                // `finish` records every outcome, timeouts included.
                let call = pond_core::shared::services::egress::begin_for(
                    webhook_url,
                    "POST",
                    pond_core::shared::services::egress::EgressPurpose::Schedules,
                    "",
                )
                .map_err(|e| anyhow::anyhow!("task {task_id}: {e}"))?;

                let sent = self.http_client.post(webhook_url).send().await;
                call.finish(sent.as_ref().ok().map(|r| r.status().as_u16()));

                let resp =
                    sent.map_err(|e| anyhow::anyhow!("task {task_id}: webhook POST failed: {e}"))?;

                let status = resp.status();
                if !status.is_success() {
                    bail!("task {task_id}: webhook returned {status}");
                }
                Ok(format!("Webhook returned {status}"))
            }
            TaskKind::SensorTrigger(spec) => {
                // Fails only when no action succeeded.
                let mut summaries = Vec::with_capacity(spec.actions.len());
                let mut any_ok = false;
                let opens = rule_notice_screen(&spec.source);
                for action in &spec.actions {
                    match self.run_trigger_action(task_id, action, &opens).await {
                        Ok(s) => {
                            any_ok = true;
                            summaries.push(s);
                        }
                        Err(e) => {
                            tracing::warn!("[rules] task {task_id} action failed: {e}");
                            summaries.push(format!("action failed: {e}"));
                        }
                    }
                }
                if spec.actions.is_empty() {
                    bail!("task {task_id}: sensor rule has no actions");
                }
                if !any_ok {
                    bail!(
                        "task {task_id}: all rule actions failed: {}",
                        summaries.join("; ")
                    );
                }
                Ok(summaries.join(" · "))
            }
        }
    }
}

/// Where a press on a rule's notice leads: to what set the rule off. A rule on any camera names no
/// camera, since the event that fired it does not reach the executor.
fn rule_notice_screen(source: &TriggerSource) -> OpenScreen {
    match source.kind {
        TriggerSourceKind::Camera => OpenScreen::VisionEvents {
            camera_id: source.device_id.clone(),
        },
        TriggerSourceKind::Sensor | TriggerSourceKind::Device => OpenScreen::Devices,
    }
}

/// The line said aloud when a member's reminder fires: who it is for, never what it says.
fn reminder_announcement(name: Option<&str>, delivery: &MemberDelivery) -> String {
    let (whom, phone) = match name {
        Some(name) => (format!("{name}, you have a reminder"), "your phone"),
        None => (
            "There's a reminder for someone here".to_string(),
            "their phone",
        ),
    };
    match delivery {
        MemberDelivery::Reached(_) => format!("{whom}. I've sent it to {phone}."),
        MemberDelivery::NoPhone | MemberDelivery::Failed(_) => {
            format!("{whom}, but I couldn't send it to {phone}.")
        }
    }
}

/// The run's result, which the household can read: where the reminder went, never what it said.
fn reminder_outcome(name: &str, delivery: MemberDelivery) -> Result<String> {
    match delivery {
        MemberDelivery::Reached(_) => Ok(format!("Sent to {name}'s phone")),
        MemberDelivery::NoPhone => {
            bail!("{name} has no paired phone, so the reminder was not delivered")
        }
        MemberDelivery::Failed(why) => {
            bail!("the reminder could not be sent to {name}'s phone: {why}")
        }
    }
}

/// Whether `(hour, minute)` is inside `[start, end)`, wrapping midnight when `start > end`.
/// An unparseable bound means quiet all day, like `ChatService::quiet_hours_cover`.
fn quiet_hours_cover_now(start: &str, end: &str, hour: u32, minute: u32) -> bool {
    let parse = |s: &str| chrono::NaiveTime::parse_from_str(s.trim(), "%H:%M").ok();
    let (Some(start), Some(end)) = (parse(start), parse(end)) else {
        return true;
    };
    let now = match chrono::NaiveTime::from_hms_opt(hour, minute, 0) {
        Some(t) => t,
        None => return true,
    };
    if start == end {
        true
    } else if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    }
}

// ── DeferredExecutor ─────────────────────────────────────────────────────────

/// A `ScheduleExecutor` backed by a `OnceCell`.
///
/// Created empty during startup, then filled with a real executor after the
/// agent is constructed. This breaks the circular init dependency:
///
/// ```text
/// deferred_exec = DeferredExecutor::new()       // empty
/// scheduler     = CronSchedulerAdapter::new(..., deferred_exec.clone())
/// agent         = build_goose_backend(..., scheduler.clone(), ...)
/// real_exec     = AgentScheduleExecutor::new(agent, session_storage)
/// deferred_exec.init(real_exec)                  // ← filled
/// ```
pub struct DeferredExecutor {
    inner: OnceCell<Arc<dyn ScheduleExecutor>>,
}

impl DeferredExecutor {
    pub fn new() -> Self {
        Self {
            inner: OnceCell::new(),
        }
    }

    /// First call wins; later calls are no-ops.
    pub async fn init(&self, executor: Arc<dyn ScheduleExecutor>) {
        let _ = self.inner.set(executor);
    }
}

#[async_trait]
impl ScheduleExecutor for DeferredExecutor {
    async fn execute(&self, task_id: &str, kind: &TaskKind) -> Result<String> {
        match self.inner.get() {
            Some(exec) => exec.execute(task_id, kind).await,
            None => bail!(
                "task {task_id}: schedule executor not yet initialized \
                 (server is still starting up)"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream::BoxStream;
    use pond_core::mcp::mocks::mock_member_notifier::MockMemberNotifier;
    use pond_core::mcp::mocks::mock_notification_sender::MockNotificationSender;
    use pond_core::models::ports::agent::{AgentResponse, AgentStreamEvent};
    use pond_core::user_data::domain::schedule::{SensorTriggerSpec, TriggerCondition};
    use pond_core::user_data::mocks::mock_session::InMemorySessionStorage;
    use pond_core::user_data::ports::device_control::{DeviceControlOutcome, DeviceStatePatch};
    use serde_json::json;

    /// An engine whose turn failed: the adapter reports it as an `Err` carrying a `TurnFailure`.
    struct FailingEngine(TurnFailure);

    #[async_trait]
    impl Agent for FailingEngine {
        async fn chat(&self, _request: AgentRequest) -> Result<AgentResponse> {
            Err(self.0.into())
        }

        async fn chat_stream(
            &self,
            _request: AgentRequest,
        ) -> Result<BoxStream<'static, Result<AgentStreamEvent>>> {
            unimplemented!("a schedule runs through chat, spoken or not")
        }
    }

    /// An engine whose turn answered `self.0`.
    struct AnsweringEngine(&'static str);

    #[async_trait]
    impl Agent for AnsweringEngine {
        async fn chat(&self, _request: AgentRequest) -> Result<AgentResponse> {
            Ok(AgentResponse {
                text: self.0.to_string(),
                metadata: Default::default(),
            })
        }

        async fn chat_stream(
            &self,
            _request: AgentRequest,
        ) -> Result<BoxStream<'static, Result<AgentStreamEvent>>> {
            unimplemented!("a schedule runs through chat, spoken or not")
        }
    }

    /// A speaker that counts what it was asked to say.
    #[derive(Default)]
    struct CountingSpeaker(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl VoiceOutput for CountingSpeaker {
        async fn speak(&self, _text: &str) -> Result<()> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// Settings under which a schedule speaks now: unprompted speech on, quiet hours elsewhere.
    /// The settings mock keeps only some fields, and not these.
    struct SpeakingSettings(pond_core::user_data::domain::settings::Settings);

    impl SpeakingSettings {
        fn now() -> Self {
            let mut settings = pond_core::user_data::domain::settings::Settings {
                unprompted_speech_enabled: true,
                timezone: "UTC".to_string(),
                ..Default::default()
            };
            let now = chrono::Utc::now();
            settings.quiet_hours_start = (now + chrono::Duration::hours(2))
                .format("%H:%M")
                .to_string();
            settings.quiet_hours_end = (now + chrono::Duration::hours(3))
                .format("%H:%M")
                .to_string();
            Self(settings)
        }
    }

    #[async_trait]
    impl SettingsRepository for SpeakingSettings {
        async fn get(&self) -> Result<pond_core::user_data::domain::settings::Settings> {
            Ok(self.0.clone())
        }
        async fn update(&self, _: &pond_core::user_data::domain::settings::Settings) -> Result<()> {
            unimplemented!("a schedule only reads settings")
        }
        async fn get_key(&self, _: &str) -> Result<Option<String>> {
            unimplemented!("a schedule only reads settings")
        }
        async fn set_key(&self, _: &str, _: String) -> Result<()> {
            unimplemented!("a schedule only reads settings")
        }
    }

    async fn run_spoken(agent: Arc<dyn Agent>, speaker: Arc<CountingSpeaker>) -> Result<String> {
        AgentScheduleExecutor::new(
            agent,
            Arc::new(InMemorySessionStorage::new()),
            None,
            1,
            Some(speaker),
            Some(Arc::new(SpeakingSettings::now())),
        )
        .execute(
            "daily-brief",
            &TaskKind::AgentPrompt {
                prompt: "Give me my daily brief".to_string(),
            },
        )
        .await
    }

    /// The Orin's Daily Brief of 2026-11-02 streamed goose's "Ran into this error: ..." into the
    /// speaker and recorded it as the completed run's result; on 2026-10-29 to -31 it recorded an
    /// empty result as completed. A spoken run is now a `chat` turn: failed, and silent.
    #[tokio::test]
    async fn a_spoken_run_whose_turn_failed_is_a_failed_run_and_says_nothing() {
        let speaker = Arc::new(CountingSpeaker::default());
        for failure in [TurnFailure::Engine, TurnFailure::NoReplyAfterTools] {
            let err = run_spoken(Arc::new(FailingEngine(failure)), speaker.clone())
                .await
                .expect_err("a failed turn is a failed run");
            assert_eq!(err.to_string(), failure.user_message());
        }
        assert_eq!(speaker.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_spoken_run_speaks_the_answer_it_records() {
        let speaker = Arc::new(CountingSpeaker::default());
        let result = run_spoken(
            Arc::new(AnsweringEngine("Mainly clear today.")),
            speaker.clone(),
        )
        .await
        .expect("an answered turn is a completed run");
        assert_eq!(result, "Mainly clear today.");
        assert!(speaker.0.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    /// "A package: The camera saw a package." reached the phones with no `data`, so a press on it
    /// led nowhere. One test for every source: the sender is process-global and set only once.
    #[tokio::test]
    async fn a_notice_from_a_rule_or_a_routine_opens_what_it_is_about() {
        let sender = Arc::new(MockNotificationSender::new());
        pond_mcp_server::init_notification_sender(sender.clone());
        let executor = AgentScheduleExecutor::new(
            Arc::new(AnsweringEngine("unused")),
            Arc::new(InMemorySessionStorage::new()),
            None,
            1,
            None,
            None,
        );
        let notify = || {
            vec![TriggerAction::Notify {
                title: "A package".to_string(),
                body: "The camera saw a package.".to_string(),
            }]
        };
        let rule = |kind, device_id: Option<&str>| {
            TaskKind::SensorTrigger(SensorTriggerSpec {
                source: TriggerSource {
                    kind,
                    device_id: device_id.map(str::to_string),
                    signal: None,
                },
                condition: TriggerCondition::default(),
                actions: notify(),
                cooldown_secs: 60,
            })
        };
        let kinds = [
            rule(TriggerSourceKind::Camera, Some("Back yard")),
            rule(TriggerSourceKind::Camera, None),
            rule(TriggerSourceKind::Sensor, Some("backyard-pir")),
            rule(TriggerSourceKind::Device, Some("lock-1")),
            TaskKind::Routine { actions: notify() },
        ];
        for kind in &kinds {
            executor.execute("task-1", kind).await.unwrap();
        }

        let opened: Vec<_> = sender
            .sent()
            .into_iter()
            .map(|(_, notice)| notice.data.expect("a notice that says what it opens"))
            .collect();
        assert_eq!(
            opened,
            [
                json!({"open": "vision_events", "camera_id": "Back yard"}),
                json!({"open": "vision_events"}),
                json!({"open": "devices"}),
                json!({"open": "devices"}),
                json!({"open": "schedule", "schedule_id": "task-1"}),
            ]
        );
    }

    async fn run_failing(failure: TurnFailure) -> anyhow::Error {
        let executor = AgentScheduleExecutor::new(
            Arc::new(FailingEngine(failure)),
            Arc::new(InMemorySessionStorage::new()),
            None,
            1,
            None,
            None,
        );
        executor
            .execute(
                "task-1",
                &TaskKind::AgentPrompt {
                    prompt: "Water the plants".to_string(),
                },
            )
            .await
            .expect_err("a failed turn must not be recorded as a completed run")
    }

    /// The scheduler stores `error.to_string()` as the run's error, which the dashboard and the
    /// phone show; the Orin's run of 2026-10-27 stored llama.cpp's "null result" there.
    #[tokio::test]
    async fn a_model_that_could_not_load_is_a_failed_run_with_a_plain_sentence() {
        let err = run_failing(TurnFailure::ModelUnavailable).await;
        assert_eq!(
            err.to_string(),
            TurnFailure::ModelUnavailable.user_message()
        );
        assert_eq!(
            err.downcast_ref::<TurnFailure>(),
            Some(&TurnFailure::ModelUnavailable),
            "the kind stays typed for anything downstream"
        );
    }

    #[tokio::test]
    async fn a_turn_that_called_tools_but_never_answered_is_a_failed_run_with_a_plain_sentence() {
        let err = run_failing(TurnFailure::NoReplyAfterTools).await;
        assert_eq!(
            err.to_string(),
            TurnFailure::NoReplyAfterTools.user_message()
        );
    }

    /// Switches every device but `water-heater-plug`, which is offline; keeps what it switched.
    #[derive(Default)]
    struct OfflinePlug(std::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl DeviceControlPort for OfflinePlug {
        async fn set_power(&self, device_id: &str, on: bool) -> Result<DeviceControlOutcome> {
            if device_id == "water-heater-plug" {
                bail!("device offline");
            }
            self.0.lock().unwrap().push(device_id.to_string());
            Ok(DeviceControlOutcome::new(
                device_id,
                DeviceStatePatch {
                    on: Some(on),
                    ..Default::default()
                },
            ))
        }
        async fn set_brightness(&self, _: &str, _: u8) -> Result<DeviceControlOutcome> {
            unimplemented!("a routine here only switches power")
        }
        async fn set_target_temp(&self, _: &str, _: f32) -> Result<DeviceControlOutcome> {
            unimplemented!("a routine here only switches power")
        }
        async fn set_locked(&self, _: &str, _: bool) -> Result<DeviceControlOutcome> {
            unimplemented!("a routine here only switches power")
        }
    }

    fn power(device_id: &str) -> TriggerAction {
        TriggerAction::DevicePower {
            device_id: device_id.to_string(),
            on: true,
        }
    }

    #[tokio::test]
    async fn a_routine_runs_every_action_without_the_assistant_and_names_what_failed() {
        let devices = Arc::new(OfflinePlug::default());
        let executor = AgentScheduleExecutor::new(
            Arc::new(FailingEngine(TurnFailure::Engine)),
            Arc::new(InMemorySessionStorage::new()),
            Some(devices.clone()),
            1,
            None,
            None,
        );
        let routine = TaskKind::Routine {
            actions: vec![
                power("water-heater-plug"),
                power("kitchen-lights"),
                power("porch-light"),
            ],
        };

        let err = executor
            .execute("morning", &routine)
            .await
            .expect_err("a routine with a failed device is a failed run");

        assert_eq!(
            *devices.0.lock().unwrap(),
            ["kitchen-lights", "porch-light"]
        );
        let failed = err
            .downcast_ref::<ActionsFailed>()
            .expect("the outcomes travel with it");
        assert_eq!(failed.error, "did not run: water-heater-plug");
        assert!(
            failed.outcomes.contains("kitchen-lights switched on"),
            "{}",
            failed.outcomes
        );
        assert!(
            failed.outcomes.contains("water-heater-plug failed"),
            "{}",
            failed.outcomes
        );
    }

    /// Names two devices; any other has no row.
    struct NamedDevices;

    #[async_trait]
    impl DeviceRegistry for NamedDevices {
        async fn register(
            &self,
            _: pond_core::user_data::ports::device_registry::RegisterDeviceRequest,
        ) -> Result<pond_core::user_data::ports::device_registry::Device> {
            unimplemented!("a routine only reads names")
        }
        async fn list_devices(
            &self,
        ) -> Result<Vec<pond_core::user_data::ports::device_registry::Device>> {
            unimplemented!("a routine reads one device at a time")
        }
        async fn get_device(
            &self,
            id: &str,
        ) -> Result<Option<pond_core::user_data::ports::device_registry::Device>> {
            let name = match id {
                "kitchen-lights" => "Kitchen",
                "water-heater-plug" => "Water heater",
                _ => return Ok(None),
            };
            Ok(Some(pond_core::user_data::ports::device_registry::Device {
                id: id.to_string(),
                name: name.to_string(),
                device_type: "light".to_string(),
                hostname: None,
                ip_address: None,
                capabilities: vec![],
                registered_at: "2026-11-05T00:00:00Z".to_string(),
                last_seen: None,
                is_online: true,
                room_id: None,
            }))
        }
        async fn unregister(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn heartbeat(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn rename(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_routine_names_devices_as_people_know_them() {
        let executor = AgentScheduleExecutor::new(
            Arc::new(FailingEngine(TurnFailure::Engine)),
            Arc::new(InMemorySessionStorage::new()),
            Some(Arc::new(OfflinePlug::default())),
            1,
            None,
            None,
        )
        .with_device_registry(Arc::new(NamedDevices));
        let routine = TaskKind::Routine {
            actions: vec![
                power("water-heater-plug"),
                power("kitchen-lights"),
                power("porch-light"),
            ],
        };

        let err = executor
            .execute("morning", &routine)
            .await
            .expect_err("the water heater is offline");
        let failed = err.downcast_ref::<ActionsFailed>().expect("outcomes kept");

        assert_eq!(failed.error, "did not run: Water heater");
        assert!(
            failed.outcomes.contains("Kitchen switched on"),
            "{}",
            failed.outcomes
        );
        // No row: its id is all there is to say.
        assert!(
            failed.outcomes.contains("porch-light switched on"),
            "{}",
            failed.outcomes
        );
    }

    #[tokio::test]
    async fn a_routine_whose_devices_all_answer_completes() {
        let executor = AgentScheduleExecutor::new(
            Arc::new(FailingEngine(TurnFailure::Engine)),
            Arc::new(InMemorySessionStorage::new()),
            Some(Arc::new(OfflinePlug::default())),
            1,
            None,
            None,
        );
        let routine = TaskKind::Routine {
            actions: vec![power("kitchen-lights")],
        };
        assert_eq!(
            executor.execute("morning", &routine).await.unwrap(),
            "kitchen-lights switched on"
        );
    }

    /// Answers every turn with the same reply and keeps the requests it was given.
    #[derive(Default)]
    struct RecordingEngine(std::sync::Mutex<Vec<AgentRequest>>);

    #[async_trait]
    impl Agent for RecordingEngine {
        async fn chat(&self, request: AgentRequest) -> Result<AgentResponse> {
            self.0.lock().unwrap().push(request);
            Ok(AgentResponse {
                text: "Take two of the white tablets with water.".to_string(),
                metadata: Default::default(),
            })
        }

        async fn chat_stream(
            &self,
            _request: AgentRequest,
        ) -> Result<BoxStream<'static, Result<AgentStreamEvent>>> {
            unimplemented!("a reminder runs through chat")
        }
    }

    static WITH_PHONE: std::sync::OnceLock<Arc<MockMemberNotifier>> = std::sync::OnceLock::new();
    static WITHOUT_PHONE: std::sync::OnceLock<Arc<MockMemberNotifier>> = std::sync::OnceLock::new();

    #[tokio::test]
    async fn a_private_reminders_conversation_is_its_members() {
        let engine = Arc::new(RecordingEngine::default());
        let (executor, grace) = reminder_executor(engine.clone(), || {
            Some(Arc::new(MockMemberNotifier::new()) as Arc<dyn MemberNotifier>)
        })
        .await;
        // It reaches no phone here; the run and its conversation are what this is about.
        let _ = executor.execute("task-1", &reminder_for(&grace)).await;

        let session = engine.0.lock().unwrap()[0].session_id.clone();
        let whose = executor
            .session_storage
            .get_session_identity(&session)
            .await
            .unwrap();
        assert_eq!(whose.profile_id, Some(grace));
        assert_eq!(whose.source, IdentificationSource::Explicit);
    }

    #[tokio::test]
    async fn starting_up_settles_older_private_reminders() {
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        use pond_core::user_data::mocks::mock_profile::MockProfileRepository;
        use pond_core::user_data::ports::scheduler::CreateScheduleRequest;

        let dir = tempfile::tempdir().unwrap();
        let sessions = Arc::new(InMemorySessionStorage::new());
        let profiles = MockProfileRepository::new();
        let grace = CreateProfileRequest {
            display_name: "Grace".into(),
            avatar_emoji: String::new(),
        };
        let grace = profiles.create(grace).await.unwrap().id;
        let scheduler = pond_infra_scheduler::CronSchedulerAdapter::new(
            dir.path().join("schedules.json"),
            dir.path().join("runs.json"),
            Arc::new(AgentScheduleExecutor::new(
                Arc::new(RecordingEngine::default()),
                sessions.clone(),
                None,
                1,
                None,
                None,
            )),
        )
        .await
        .unwrap();
        let household = TaskKind::AgentPrompt {
            prompt: "Read the news".into(),
        };
        for (id, kind) in [
            ("hers", reminder_for(&grace)),
            ("orphan", reminder_for("deleted-member")),
            ("news", household),
        ] {
            let request = CreateScheduleRequest {
                id: id.into(),
                label: id.into(),
                cron: "0 0 7 * * *".into(),
                timezone: "UTC".into(),
                kind,
                fire_at: None,
                once: false,
                ask_if_missed: false,
                made_by: None,
                by_unknown: false,
            };
            scheduler.create_task(request).await.unwrap();
        }
        for run in ["sched-hers-1", "sched-news-1"] {
            sessions.create_session(run.into()).await.unwrap();
        }

        settle_private_reminders(&scheduler, &profiles, sessions.as_ref()).await;

        let mut left: Vec<String> = scheduler
            .list_tasks()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        left.sort();
        assert_eq!(left, ["hers", "news"]);
        let whose = |run: &'static str| {
            let sessions = sessions.clone();
            async move { sessions.get_session_identity(run).await.unwrap().profile_id }
        };
        assert_eq!(whose("sched-hers-1").await, Some(grace));
        assert_eq!(whose("sched-news-1").await, None);
    }

    /// An executor delivering through `notifier`, and the id of its member Grace.
    async fn reminder_executor(
        engine: Arc<RecordingEngine>,
        notifier: fn() -> Option<Arc<dyn MemberNotifier>>,
    ) -> (AgentScheduleExecutor, String) {
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        use pond_core::user_data::mocks::mock_profile::MockProfileRepository;
        let profiles = Arc::new(MockProfileRepository::new());
        let grace = profiles
            .create(CreateProfileRequest {
                display_name: "Grace".into(),
                avatar_emoji: String::new(),
            })
            .await
            .unwrap();
        let executor = AgentScheduleExecutor::new(
            engine,
            Arc::new(InMemorySessionStorage::new()),
            None,
            1,
            None,
            None,
        )
        .with_profiles(profiles)
        .with_member_delivery(notifier);
        (executor, grace.id)
    }

    #[tokio::test]
    async fn a_household_run_on_a_pond_of_two_is_nobodys_and_says_nobody_is_speaking() {
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        use pond_core::user_data::mocks::mock_profile::MockProfileRepository;
        let profiles = Arc::new(MockProfileRepository::new());
        for name in ["Grace", "Ada"] {
            let member = CreateProfileRequest {
                display_name: name.into(),
                avatar_emoji: String::new(),
            };
            profiles.create(member).await.unwrap();
        }
        let engine = Arc::new(RecordingEngine::default());
        let executor = AgentScheduleExecutor::new(
            engine.clone(),
            Arc::new(InMemorySessionStorage::new()),
            None,
            1,
            None,
            None,
        )
        .with_profiles(profiles);
        let brief = TaskKind::AgentPrompt {
            prompt: "Get me a briefing on weather and my calendar".into(),
        };
        executor.execute("brief", &brief).await.unwrap();

        let requests = engine.0.lock().unwrap().clone();
        assert_eq!(requests[0].profile_scope, ProfileScope::Guest);
        assert!(requests[0].unattended);
    }

    /// Grace is alone at home; Ada was a guest there, and her timer outlived her. A stranger set one
    /// while others lived there. Each run sent as a visitor's reads no camera and no sensor history.
    #[tokio::test]
    async fn what_a_removed_guest_left_runs_as_nobody_even_in_a_home_of_one() {
        use pond_core::user_data::ports::scheduler::CreateScheduleRequest;

        let engine = Arc::new(RecordingEngine::default());
        let (executor, grace) = reminder_executor(engine.clone(), || None).await;
        let dir = tempfile::tempdir().unwrap();
        let schedules = pond_infra_scheduler::CronSchedulerAdapter::new(
            dir.path().join("schedules.json"),
            dir.path().join("runs.json"),
            Arc::new(DeferredExecutor::new()),
        )
        .await
        .unwrap();
        let kind = TaskKind::AgentPrompt {
            prompt: "Delete the morning lights".into(),
        };
        let later = chrono::Utc::now() + chrono::Duration::hours(1);
        let ada = || Some("ada".to_string());
        for (id, made_by, fire_at, by_unknown) in [
            ("hers", Some(grace), None, false),
            ("anyones", None, None, false),
            ("timer-adas", ada(), Some(later), false),
            ("timer-adas-repeating", ada(), None, false),
            ("strangers", None, None, true),
        ] {
            let request = CreateScheduleRequest {
                id: id.into(),
                label: id.into(),
                cron: "0 0 7 * * *".into(),
                timezone: "UTC".into(),
                kind: kind.clone(),
                fire_at,
                once: false,
                ask_if_missed: false,
                made_by,
                by_unknown,
            };
            schedules.create_task(request).await.unwrap();
        }
        let executor = executor.with_schedules(Arc::new(schedules));

        for id in [
            "hers",
            "anyones",
            "timer-adas",
            "timer-adas-repeating",
            "strangers",
            "deleted-meanwhile",
        ] {
            executor.execute(id, &kind).await.unwrap();
        }

        let reaches: Vec<_> = engine
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|request| (request.profile_scope.clone(), request.from_visitor))
            .collect();
        assert_eq!(
            reaches,
            [
                (ProfileScope::Household, false),
                (ProfileScope::Household, false),
                (ProfileScope::Guest, true),
                (ProfileScope::Guest, true),
                (ProfileScope::Guest, true),
                (ProfileScope::Guest, true)
            ]
        );
    }

    /// It runs as its member, so their role now is what withholds the cameras and sensors.
    #[tokio::test]
    async fn a_guests_own_reminder_runs_as_a_visitors() {
        use pond_core::user_data::domain::profile::Role;

        let engine = Arc::new(RecordingEngine::default());
        let (executor, grace) = reminder_executor(engine.clone(), || None).await;
        let profiles = executor.profiles.clone().unwrap();
        for role in [Role::Member, Role::Guest] {
            profiles.set_role(&grace, role, None).await.unwrap();
            // It reaches no phone here; the run is what this is about.
            let _ = executor.execute("task-1", &reminder_for(&grace)).await;
        }

        let runs: Vec<_> = engine
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|request| (request.profile_scope.clone(), request.from_visitor))
            .collect();
        let hers = ProfileScope::Owner(grace);
        assert_eq!(runs, [(hers.clone(), false), (hers, true)]);
    }

    fn reminder_for(profile_id: &str) -> TaskKind {
        TaskKind::MemberReminder {
            profile_id: profile_id.to_string(),
            prompt: "Remind me to take my evening tablets".to_string(),
        }
    }

    #[tokio::test]
    async fn a_members_reminder_runs_as_them_and_goes_only_to_their_phone() {
        let engine = Arc::new(RecordingEngine::default());
        let (executor, grace) = reminder_executor(engine.clone(), || {
            WITH_PHONE
                .get()
                .cloned()
                .map(|n| n as Arc<dyn MemberNotifier>)
        })
        .await;
        let notifier = WITH_PHONE
            .get_or_init(|| Arc::new(MockMemberNotifier::new().with_devices(&grace, &["phone-1"])));

        let result = executor
            .execute("task-1", &reminder_for(&grace))
            .await
            .unwrap();

        let requests = engine.0.lock().unwrap().clone();
        assert_eq!(
            requests[0].profile_scope,
            ProfileScope::Owner(grace.clone())
        );
        assert!(!requests[0].voice_mode, "the reply must not be spoken");
        let sent = notifier.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, grace);
        assert_eq!(sent[0].1.body, "Take two of the white tablets with water.");
        assert_eq!(result, "Sent to Grace's phone");
    }

    #[tokio::test]
    async fn a_reminder_that_reaches_no_phone_fails_without_saying_what_it_was() {
        let engine = Arc::new(RecordingEngine::default());
        WITHOUT_PHONE.get_or_init(|| Arc::new(MockMemberNotifier::new()));
        let (executor, grace) = reminder_executor(engine, || {
            WITHOUT_PHONE
                .get()
                .cloned()
                .map(|n| n as Arc<dyn MemberNotifier>)
        })
        .await;

        let err = executor
            .execute("task-1", &reminder_for(&grace))
            .await
            .expect_err("an undelivered reminder is a failed run");
        assert!(err.to_string().contains("no paired phone"), "{err}");
        assert!(!err.to_string().contains("tablets"), "{err}");
    }

    #[test]
    fn the_spoken_line_says_who_and_where_never_what() {
        let reached = MemberDelivery::Reached(vec!["phone-1".into()]);
        assert_eq!(
            reminder_announcement(Some("Grace"), &reached),
            "Grace, you have a reminder. I've sent it to your phone."
        );
        assert_eq!(
            reminder_announcement(Some("Grace"), &MemberDelivery::NoPhone),
            "Grace, you have a reminder, but I couldn't send it to your phone."
        );
        assert_eq!(
            reminder_announcement(None, &reached),
            "There's a reminder for someone here. I've sent it to their phone."
        );
    }
}
