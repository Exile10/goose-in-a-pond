//! Device MCP server: registered devices, user profile and user skills.

use chrono::{DateTime, Utc};
use pond_core::models::domain::audio_device::{
    AudioDevice, AudioDeviceStatus, AudioDirection, ChoiceBasis,
};
use pond_core::shared::domain::todo::zone;
use pond_core::shared::services::child_sessions::{process_child_sessions, ChildSessionRegistry};
use pond_core::shared::services::connector_hub::ago;
use pond_core::shared::services::turn_authority::TurnAuthorityRegistry;
use pond_core::user_data::ports::device_registry::{
    device_type_label, Device, DeviceRegistry, DESKTOP_DEVICE_TYPE,
};
use pond_core::user_data::ports::guest_device_access::GuestDeviceAccess;
use pond_core::user_data::ports::guest_room_access::GuestRoomAccess;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::ports::room_registry::RoomRegistry;
use pond_core::user_data::ports::settings::SettingsRepository;
use pond_core::user_data::ports::skill::UserSkillRepository;
use pond_core::user_data::services::device_edit::is_paired_client;
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, ErrorCode, ErrorData, Implementation, InitializeResult,
        ProtocolVersion, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;

use crate::asker::{device_caller, Asker};
use crate::guest_devices::DeviceReach;

// ── Parameter structs ──────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetRecipeParams {
    /// Recipe name (slug).
    pub name: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct AudioDeviceParams {
    /// "speaker" or "microphone"
    pub which: String,
    /// Its name, or "automatic"; omit to list
    pub device: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct LoadSkillParams {
    /// Skill name, exactly as shown by `list_skills`.
    pub name: String,
}

// ── MCP server ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct DeviceMcpServer {
    device_registry: Arc<dyn DeviceRegistry + Send + Sync>,
    room_registry: Arc<dyn RoomRegistry + Send + Sync>,
    guest_room_access: Arc<dyn GuestRoomAccess + Send + Sync>,
    guest_device_access: Arc<dyn GuestDeviceAccess + Send + Sync>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
    skill_repo: Arc<dyn UserSkillRepository + Send + Sync>,
    /// The caller's role, and the household's size for a caller no live turn resolves.
    profile_repo: Arc<dyn ProfileRepository + Send + Sync>,
    /// Live turns by engine session; `None` reads the registry installed with the orchestrator.
    turns: Option<Arc<TurnAuthorityRegistry>>,
    children: Arc<ChildSessionRegistry>,
    /// Who is asking to change a setting of the home.
    asker: Asker,
    #[allow(dead_code)] // accessed by rmcp's generated tool_handler code
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl DeviceMcpServer {
    /// Every tool this server exposes, without constructing it; `tool_router()` is module-private.
    pub(crate) fn tool_defs() -> Vec<rmcp::model::Tool> {
        Self::tool_router().list_all()
    }

    pub fn new(
        device_registry: Arc<dyn DeviceRegistry + Send + Sync>,
        room_registry: Arc<dyn RoomRegistry + Send + Sync>,
        guest_room_access: Arc<dyn GuestRoomAccess + Send + Sync>,
        guest_device_access: Arc<dyn GuestDeviceAccess + Send + Sync>,
        settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
        skill_repo: Arc<dyn UserSkillRepository + Send + Sync>,
        profile_repo: Arc<dyn ProfileRepository + Send + Sync>,
    ) -> Self {
        Self {
            device_registry,
            room_registry,
            guest_room_access,
            guest_device_access,
            settings_repo,
            skill_repo,
            profile_repo,
            turns: None,
            children: process_child_sessions(),
            asker: Asker::installed(),
            tool_router: Self::tool_router(),
        }
    }

    /// Resolves callers from these registries instead of the process's own -- for tests, which
    /// must not share live-turn state with the rest of the test binary.
    #[cfg(test)]
    fn with_registries(
        mut self,
        turns: Arc<TurnAuthorityRegistry>,
        children: Arc<ChildSessionRegistry>,
    ) -> Self {
        self.asker.turns = Some(turns.clone());
        self.turns = Some(turns);
        self.children = children;
        self
    }

    #[tool(
        description = "List devices, status, when last online, and what each can be told to \
                       do. For exact accepted values (modes, limits, sensor units): \
                       describe_device."
    )]
    async fn list_registered_devices(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        match self.device_registry.list_devices().await {
            Ok(devices) => {
                // A guest only ever sees what it may also control.
                let profiles = self.profile_repo.as_ref();
                let scheduler = self.asker.scheduler.get();
                let (scope, role) = device_caller(
                    &ctx,
                    self.turns.clone(),
                    &self.children,
                    profiles,
                    scheduler.as_deref(),
                )
                .await;
                let reach = DeviceReach::of(
                    &scope,
                    role,
                    self.guest_room_access.as_ref(),
                    self.guest_device_access.as_ref(),
                    profiles,
                )
                .await;
                // Whether a phone or dashboard is online tells when its owner is about, so a guest
                // is told of none of them, not even one in a room they may use.
                let visitor = reach.is_held()
                    || crate::session_meta::turn_is_a_visitors(&ctx.meta, self.turns.clone());
                let (withheld, devices): (Vec<_>, Vec<_>) = devices
                    .into_iter()
                    .filter(|d| reach.may_use(d).is_ok())
                    .partition(|d| visitor && is_paired_client(&d.device_type));
                if !withheld.is_empty() {
                    tracing::info!(
                        kind = "paired_devices_withheld",
                        tool = "list_registered_devices",
                        count = withheld.len(),
                        "a guest was told of the home's devices without its phones and dashboards"
                    );
                }

                // The model answers in room names, so it is never handed an id to read out.
                let rooms: std::collections::HashMap<String, String> = match self
                    .room_registry
                    .list_rooms()
                    .await
                {
                    Ok(list) => list.into_iter().map(|r| (r.id, r.name)).collect(),
                    Err(e) => {
                        tracing::warn!(error = %e, "list_registered_devices: could not read the rooms");
                        Default::default()
                    }
                };
                let room_of = |d: &Device| room_name(d.room_id.as_deref(), &rooms);
                let home_zone = match self.settings_repo.get().await {
                    Ok(settings) => zone(&settings.timezone),
                    Err(e) => {
                        tracing::warn!(error = %e, "list_registered_devices: could not read the home's timezone; times are in UTC");
                        zone("")
                    }
                };
                let now = Utc::now();
                let text = if devices.is_empty() {
                    if visitor {
                        "No devices are available to a guest here.".to_string()
                    } else {
                        "No devices registered.".to_string()
                    }
                } else {
                    devices
                        .iter()
                        .map(|d| {
                            // Capabilities spare the model trial-and-error in front of the user.
                            let can = if d.capabilities.is_empty() {
                                String::new()
                            } else {
                                format!(" — {}", d.capabilities.join(", "))
                            };
                            format!(
                                "- {} ({}) in {}: {}{can}",
                                d.name,
                                device_type_label(&d.device_type),
                                room_of(d),
                                presence(d, now, home_zone)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };

                if !devices.is_empty() {
                    let ui_devices: Vec<serde_json::Value> = devices
                        .iter()
                        .map(|d| {
                            serde_json::json!({
                                "name": d.name,
                                "is_online": d.is_online,
                                "last_seen": d.last_seen,
                                "registered_at": d.registered_at,
                                "device_type": d.device_type,
                                "room": room_of(d),
                                "kind_label": device_type_label(&d.device_type),
                            })
                        })
                        .collect();
                    let ui_data = serde_json::json!({ "devices": ui_devices });
                    return Ok(crate::format::with_card(text, "devices", &ui_data));
                }

                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(e) => Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("Error listing devices: {}", e),
                None,
            )),
        }
    }

    #[tool(
        description = "Switch the speaker or microphone ('use the USB speaker'), or back to \
                       automatic. No device: lists them."
    )]
    async fn set_audio_device(
        &self,
        ctx: RequestContext<RoleServer>,
        params: Parameters<AudioDeviceParams>,
    ) -> Result<CallToolResult, ErrorData> {
        use crate::audio::{self, Pick};
        let text = |t: String| Ok(CallToolResult::success(vec![ContentBlock::text(t)]));
        // Before anything is listed: the names are the household's own headphones and speakers.
        if crate::session_meta::turn_is_a_visitors(&ctx.meta, self.turns.clone())
            || self.asker.is_a_guest(&ctx.meta).await
        {
            tracing::info!(
                kind = "setting_refused",
                tool = "set_audio_device",
                "refused a visitor who asked about the home's speaker or microphone in chat"
            );
            return text(
                "Nothing was changed: guests can't see or switch this home's speakers and \
                 microphones. A member can."
                    .into(),
            );
        }
        let said = params.0.device.as_deref().map(str::trim).unwrap_or("");
        // Naming no device only lists them, which a follow-up nobody recognised may still ask.
        let only_lists = said.is_empty() && self.asker.is_an_unknown_follow_up(&ctx.meta);
        if !only_lists {
            let refused = self
                .asker
                .why_not_a_setting(&ctx.meta, "set_audio_device")
                .await;
            if let Some(why) = refused {
                return text(why.into());
            }
        }
        let Some(control) = audio::audio_control() else {
            return text("This pond is not choosing its own speaker and microphone here.".into());
        };
        let Some(direction) = audio::direction_of(&params.0.which) else {
            return text("Say which: \"speaker\" or \"microphone\".".into());
        };
        let blocking = |f: Box<dyn FnOnce() -> AudioDeviceStatus + Send>| async move {
            tokio::task::spawn_blocking(f).await.map_err(|e| {
                ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    format!("audio devices: {e}"),
                    None,
                )
            })
        };
        let c = control.clone();
        let before = blocking(Box::new(move || c.status())).await?;
        let choice = match direction {
            AudioDirection::Input => &before.input,
            AudioDirection::Output => &before.output,
        };
        if said.is_empty() {
            return text(audio::listing(choice));
        }
        if choice.basis == ChoiceBasis::MicOff {
            return text("The microphone is off in Settings, so there is none to switch.".into());
        }
        let known: Vec<AudioDevice> = choice.devices.iter().map(|p| p.device.clone()).collect();
        let (pin, asked) = match audio::resolve(&known, said) {
            Pick::Automatic => (String::new(), None),
            Pick::One(d) => (d.id.clone(), Some(d)),
            Pick::Several(labels) => {
                return text(format!("Which one: {}?", labels.join(", ")));
            }
            Pick::Nothing => {
                return text(format!(
                    "No {} called '{said}'. {}",
                    direction.noun(),
                    audio::listing(choice)
                ));
            }
        };
        let key = audio::pin_key(direction);
        let saved = async {
            self.settings_repo.set_key(key, pin).await?;
            self.settings_repo
                .mark_user_set(&std::iter::once(key.to_string()).collect())
                .await
        };
        if let Err(e) = saved.await {
            return Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("could not save the {}: {e}", direction.noun()),
                None,
            ));
        }
        // A running voice session chooses again on its own thread and may play its test sound
        // first, so its answer is waited for.
        let after = blocking(Box::new(move || {
            control.reselect();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                let now = control.status();
                if now.updated_at_ms > before.updated_at_ms || std::time::Instant::now() >= deadline
                {
                    return now;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }))
        .await?;
        let choice = match direction {
            AudioDirection::Input => &after.input,
            AudioDirection::Output => &after.output,
        };
        text(audio::outcome(choice, asked.as_ref()))
    }

    #[tool(
        description = "List active user skills by name and description. Call load_skill to get \
                        a skill's full instructions."
    )]
    async fn list_skills(
        &self,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let skills = self.skill_repo.list_active().await.map_err(|e| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("Skills error: {}", e),
                None,
            )
        })?;
        let text = if skills.is_empty() {
            "No active skills.".to_string()
        } else {
            skills
                .iter()
                .map(|s| format!("- {}: {}", s.name, s.description))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    #[tool(description = "Load a user skill's full instructions into context by name.")]
    async fn load_skill(
        &self,
        ctx: RequestContext<RoleServer>,
        params: Parameters<LoadSkillParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let skill = self
            .skill_repo
            .get_by_name(&params.0.name)
            .await
            .map_err(|e| {
                ErrorData::new(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Skills error: {}", e),
                    None,
                )
            })?;
        match skill {
            None => {
                let active = self.skill_repo.list_active().await.unwrap_or_default();
                let requested = params.0.name.to_lowercase();
                let suggestions: Vec<&str> = active
                    .iter()
                    .filter(|s| {
                        s.name.to_lowercase().contains(&requested)
                            || requested.contains(&s.name.to_lowercase())
                    })
                    .take(3)
                    .map(|s| s.name.as_str())
                    .collect();
                let hint = if suggestions.is_empty() {
                    "Call list_skills to see the active skills.".to_string()
                } else {
                    format!("Did you mean: {}?", suggestions.join(", "))
                };
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    crate::format::format_dead_end(
                        &format!("an active skill named '{}'", params.0.name),
                        &hint,
                    ),
                )]))
            }
            // Every skill is one the household wrote or installed; the pond ships none.
            Some(s) if crate::session_meta::turn_is_a_visitors(&ctx.meta, self.turns.clone()) => {
                tracing::info!(
                    target: "giap::trace",
                    kind = "household_words_withheld",
                    what = "skills",
                    count = 1,
                    "a visitor's turn was not given a household skill's instructions"
                );
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "Skill: {}\n{}\n\nIts instructions are the household's, and this person is \
                     visiting, so they are not shown. Do not call load_skill again for it: help \
                     without it, and say a member of the household can use it.",
                    s.name, s.description
                ))]))
            }
            Some(s) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "Skill: {}\n{}\n\n{}",
                s.name, s.description, s.content
            ))])),
        }
    }
}

#[tool_handler]
impl ServerHandler for DeviceMcpServer {
    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2024_11_05)
            .with_server_info(Implementation::new(
                "giap-device",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "GIAP Device MCP server — device registry, user profile, model configuration, \
                 skills, and agent recipes.\n\n\
                 Tools: list_registered_devices, \
                 get_model_assignments (active LLM config), list_skills (active user skill \
                 names + descriptions), load_skill (a skill's full instructions by name — call \
                 this when a listed skill looks relevant before acting on it), \
                 get_recipe (YAML agent recipe by name), set_audio_device (switch the \
                 speaker or microphone, or list them).",
            )
    }
}

// ── Static deps + spawn function for Goose builtin registry ──────────────

use std::sync::OnceLock;
use tokio::io::DuplexStream;

struct DeviceDeps {
    device_registry: Arc<dyn DeviceRegistry + Send + Sync>,
    room_registry: Arc<dyn RoomRegistry + Send + Sync>,
    guest_room_access: Arc<dyn GuestRoomAccess + Send + Sync>,
    guest_device_access: Arc<dyn GuestDeviceAccess + Send + Sync>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
    skill_repo: Arc<dyn UserSkillRepository + Send + Sync>,
    profile_repo: Arc<dyn ProfileRepository + Send + Sync>,
}

static DEVICE_DEPS: OnceLock<DeviceDeps> = OnceLock::new();

/// What a device in no room is placed in, as the app and the dashboard name it.
const UNASSIGNED: &str = "Unassigned";

/// Whether a device is online, and when it last was if it is not, on the home's clock. A dashboard is
/// open or not, as the app says it. A stored time that cannot be read leaves the state alone.
fn presence(device: &Device, now: DateTime<Utc>, home_zone: chrono_tz::Tz) -> String {
    if device.is_online {
        return "online".to_string();
    }
    let (state, last) = if device.device_type == DESKTOP_DEVICE_TYPE {
        ("not open", "last open")
    } else {
        ("offline", "last seen")
    };
    let read = |time: &str| {
        DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|at| at.with_timezone(&Utc))
    };
    match &device.last_seen {
        Some(seen) => match read(seen) {
            Some(at) => format!(
                "{state}, {last} {} ({})",
                ago(now, at),
                crate::format::home_stamp(at, home_zone)
            ),
            None => state.to_string(),
        },
        None => match read(&device.registered_at) {
            Some(added) => format!(
                "{state}, never seen since it was added on {}",
                added.with_timezone(&home_zone).format("%Y-%m-%d")
            ),
            None => format!("{state}, never seen"),
        },
    }
}

/// The name of the room `room_id` names, or "Unassigned" for none or one not found: never the id.
fn room_name(room_id: Option<&str>, rooms: &std::collections::HashMap<String, String>) -> String {
    room_id
        .and_then(|id| rooms.get(id).cloned())
        .unwrap_or_else(|| UNASSIGNED.to_string())
}

/// Room names by id. Empty without the registry or when it fails, which names every room
/// "Unassigned" rather than showing an id; the failure is logged.

/// Initialize device server dependencies. Call once at startup.
pub fn init_device_deps(
    device_registry: Arc<dyn DeviceRegistry + Send + Sync>,
    room_registry: Arc<dyn RoomRegistry + Send + Sync>,
    guest_room_access: Arc<dyn GuestRoomAccess + Send + Sync>,
    guest_device_access: Arc<dyn GuestDeviceAccess + Send + Sync>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
    skill_repo: Arc<dyn UserSkillRepository + Send + Sync>,
    profile_repo: Arc<dyn ProfileRepository + Send + Sync>,
) {
    let _ = DEVICE_DEPS.set(DeviceDeps {
        device_registry,
        room_registry,
        guest_room_access,
        guest_device_access,
        settings_repo,
        skill_repo,
        profile_repo,
    });
}

/// Spawn function compatible with Goose's `SpawnServerFn` type.
pub fn spawn_device_server(reader: DuplexStream, writer: DuplexStream) {
    // Not every binary installs these deps; a panic here would take down every builtin server.
    let Some(deps) = DEVICE_DEPS.get() else {
        tracing::error!(
            "spawn_device_server called before init_device_deps — extension will not start"
        );
        return;
    };
    let server = DeviceMcpServer::new(
        deps.device_registry.clone(),
        deps.room_registry.clone(),
        deps.guest_room_access.clone(),
        deps.guest_device_access.clone(),
        deps.settings_repo.clone(),
        deps.skill_repo.clone(),
        deps.profile_repo.clone(),
    );
    crate::serve_builtin("giap-device", server, reader, writer);
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_placed_by_its_rooms_name_never_its_id() {
        let rooms: std::collections::HashMap<String, String> =
            [("469a80eb-1e60".to_string(), "Living Room".to_string())].into();
        assert_eq!(room_name(Some("469a80eb-1e60"), &rooms), "Living Room");
        assert_eq!(room_name(None, &rooms), "Unassigned");
        // A room deleted, or rooms that could not be read: still not the id.
        assert_eq!(room_name(Some("gone"), &rooms), "Unassigned");
        assert_eq!(
            room_name(Some("469a80eb-1e60"), &Default::default()),
            "Unassigned"
        );
    }
    use async_trait::async_trait;
    use pond_core::user_data::domain::profile::{ProfileScope, Role};
    use pond_core::user_data::domain::settings::Settings;
    use pond_core::user_data::domain::skill::UserSkill;
    use pond_core::user_data::ports::device_registry::RegisterDeviceRequest;

    struct StubDeviceRegistry;
    #[async_trait]
    impl DeviceRegistry for StubDeviceRegistry {
        async fn register(&self, _: RegisterDeviceRequest) -> anyhow::Result<Device> {
            unimplemented!()
        }
        async fn list_devices(&self) -> anyhow::Result<Vec<Device>> {
            Ok(vec![])
        }
        async fn get_device(&self, _: &str) -> anyhow::Result<Option<Device>> {
            Ok(None)
        }
        async fn unregister(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn heartbeat(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    use pond_core::user_data::mocks::mock_room_registry::MockRoomRegistry;

    struct StubSettings;
    #[async_trait]
    impl SettingsRepository for StubSettings {
        async fn get(&self) -> anyhow::Result<Settings> {
            Ok(Settings::default())
        }
        async fn update(&self, _: &Settings) -> anyhow::Result<()> {
            Ok(())
        }
        async fn get_key(&self, _: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        async fn set_key(&self, _: &str, _: String) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct StubSkills;
    #[async_trait]
    impl UserSkillRepository for StubSkills {
        async fn list_active(&self) -> anyhow::Result<Vec<UserSkill>> {
            Ok(vec![])
        }
        async fn list_all(&self) -> anyhow::Result<Vec<UserSkill>> {
            Ok(vec![])
        }
        async fn get(&self, _: &str) -> anyhow::Result<Option<UserSkill>> {
            Ok(None)
        }
        async fn get_by_name(&self, _: &str) -> anyhow::Result<Option<UserSkill>> {
            Ok(None)
        }
        async fn create(&self, _: &UserSkill) -> anyhow::Result<()> {
            Ok(())
        }
        async fn update(&self, _: &UserSkill) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn test_server() -> DeviceMcpServer {
        DeviceMcpServer::new(
            Arc::new(StubDeviceRegistry),
            Arc::new(MockRoomRegistry),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            Arc::new(StubSettings),
            Arc::new(StubSkills),
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
        )
    }

    #[test]
    fn server_constructs() {
        let _server = test_server();
    }

    struct StubSkillsWithData;
    #[async_trait]
    impl UserSkillRepository for StubSkillsWithData {
        async fn list_active(&self) -> anyhow::Result<Vec<UserSkill>> {
            Ok(vec![UserSkill {
                id: "1".to_string(),
                name: "morning-briefing".to_string(),
                description: "Summarizes the day each morning.".to_string(),
                icon: "sparkles".to_string(),
                content: "Read the calendar and weather, then summarize.".to_string(),
                active: true,
                created_at: "2026-01-01T00:00:00Z".to_string(),
            }])
        }
        async fn list_all(&self) -> anyhow::Result<Vec<UserSkill>> {
            self.list_active().await
        }
        async fn get(&self, _: &str) -> anyhow::Result<Option<UserSkill>> {
            Ok(None)
        }
        async fn get_by_name(&self, name: &str) -> anyhow::Result<Option<UserSkill>> {
            Ok(self
                .list_active()
                .await?
                .into_iter()
                .find(|s| s.name == name))
        }
        async fn create(&self, _: &UserSkill) -> anyhow::Result<()> {
            Ok(())
        }
        async fn update(&self, _: &UserSkill) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn test_server_with_skill() -> DeviceMcpServer {
        DeviceMcpServer::new(
            Arc::new(StubDeviceRegistry),
            Arc::new(MockRoomRegistry),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            Arc::new(StubSettings),
            Arc::new(StubSkillsWithData),
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
        )
    }

    async fn make_ctx(server: DeviceMcpServer) -> RequestContext<RoleServer> {
        use rmcp::model::RequestId;
        use rmcp::service::serve_directly;

        let (_client, stream) = tokio::io::duplex(64);
        let running = serve_directly(server, stream, None);
        RequestContext::new(RequestId::Number(0), running.peer().clone())
    }

    fn tool_text(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Records the pin the tool saves, so the fake control can choose it as the pond would.
    #[derive(Default)]
    struct PinSettings {
        set: std::sync::Mutex<Vec<(String, String)>>,
        marked: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait]
    impl SettingsRepository for PinSettings {
        async fn get(&self) -> anyhow::Result<Settings> {
            Ok(Settings::default())
        }
        async fn update(&self, _: &Settings) -> anyhow::Result<()> {
            Ok(())
        }
        async fn get_key(&self, _: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        async fn set_key(&self, key: &str, value: String) -> anyhow::Result<()> {
            self.set.lock().unwrap().push((key.to_string(), value));
            Ok(())
        }
        async fn mark_user_set(
            &self,
            keys: &std::collections::HashSet<String>,
        ) -> anyhow::Result<()> {
            self.marked.lock().unwrap().extend(keys.iter().cloned());
            Ok(())
        }
    }

    struct FakeAudio {
        settings: Arc<PinSettings>,
        status: std::sync::Mutex<AudioDeviceStatus>,
    }
    impl pond_core::models::ports::audio_devices::AudioDeviceControl for FakeAudio {
        fn status(&self) -> AudioDeviceStatus {
            self.status.lock().unwrap().clone()
        }
        fn retest(&self, _: bool) -> AudioDeviceStatus {
            self.status()
        }
        fn reselect(&self) {
            use pond_core::models::domain::audio_device::{choose, ProbeOutcome, ProbedDevice};
            let pin = self
                .settings
                .set
                .lock()
                .unwrap()
                .last()
                .map(|(_, v)| v.clone());
            let mut status = self.status.lock().unwrap();
            let probed: Vec<ProbedDevice> = status
                .output
                .devices
                .iter()
                .map(|p| ProbedDevice::new(p.device.clone(), ProbeOutcome::Accepting))
                .collect();
            status.output = choose(AudioDirection::Output, probed, pin.as_deref(), false);
            status.updated_at_ms += 1;
        }
    }

    #[tokio::test]
    async fn asking_for_a_speaker_by_name_pins_it_and_reports_the_switch() {
        use pond_core::models::domain::audio_device::{
            choose, AudioChoice, DeviceKind, ProbeOutcome, ProbedDevice,
        };
        let settings = Arc::new(PinSettings::default());
        let mut usb = AudioDevice::new("sysdefault:CARD=Device", false, DeviceKind::Hardware);
        usb.label = "USB PnP Audio Device".into();
        let speakers = vec![
            ProbedDevice::new(
                AudioDevice::new("Built-in speakers", true, DeviceKind::Hardware),
                ProbeOutcome::Accepting,
            ),
            ProbedDevice::new(usb, ProbeOutcome::Untested),
        ];
        let status = AudioDeviceStatus {
            input: AudioChoice::mic_off(None),
            output: choose(AudioDirection::Output, speakers, None, false),
            updated_at_ms: 1,
            source: "serve".into(),
            pid: 1,
            raised: Vec::new(),
            sound_server: None,
        };
        crate::audio::init_audio_control(Arc::new(FakeAudio {
            settings: settings.clone(),
            status: std::sync::Mutex::new(status),
        }));
        let server = DeviceMcpServer::new(
            Arc::new(StubDeviceRegistry),
            Arc::new(MockRoomRegistry),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            settings.clone(),
            Arc::new(StubSkills),
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
        );
        let ask = |which: &str, device: Option<&str>| {
            let server = server.clone();
            let params = AudioDeviceParams {
                which: which.into(),
                device: device.map(str::to_string),
            };
            async move {
                let ctx = make_ctx(server.clone()).await;
                tool_text(
                    &server
                        .set_audio_device(ctx, Parameters(params))
                        .await
                        .unwrap(),
                )
            }
        };

        let listed = ask("speaker", None).await;
        assert_eq!(
            listed,
            "Speakers: Built-in speakers (in use), USB PnP Audio Device. Chosen automatically."
        );
        let in_a_turn = |server: DeviceMcpServer, device: Option<&str>| {
            let params = AudioDeviceParams {
                which: "speaker".into(),
                device: device.map(str::to_string),
            };
            async move {
                let mut ctx = make_ctx(server.clone()).await;
                ctx.meta = crate::session_meta::fakes::meta();
                let reply = server.set_audio_device(ctx, Parameters(params)).await;
                tool_text(&reply.unwrap())
            }
        };
        // Sent from a phone linked to nobody, or said by a voice in the room nobody recognised.
        let unknowns = |from_visitor: bool| {
            use pond_core::shared::domain::orchestration::DelegationAuthority;
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn =
                DelegationAuthority::for_turn("s", ProfileScope::Guest, ["giap-device__set_audio"])
                    .with_visitor(from_visitor);
            let lease = turns.publish("engine-1", turn, Default::default());
            let server = server
                .clone()
                .with_registries(turns, Arc::new(ChildSessionRegistry::new()));
            (server, lease)
        };
        let mut a_guests = server.clone();
        a_guests.asker = crate::asker::fakes::asked_by(Role::Guest).await;
        let (tablet, _tablets_turn) = unknowns(true);
        for visitor in [a_guests, tablet] {
            for device in [None, Some("the USB speaker"), Some("the headphones")] {
                let refused = in_a_turn(visitor.clone(), device).await;
                assert!(refused.contains("guests can't"), "{device:?}: {refused}");
                assert!(!refused.contains("USB"), "{device:?}: {refused}");
            }
        }
        assert!(settings.set.lock().unwrap().is_empty());
        let (room, _rooms_turn) = unknowns(false);
        for device in [None, Some("the USB speaker"), Some("the headphones")] {
            let refused = in_a_turn(room.clone(), device).await;
            assert!(refused.contains("don't recognise who"), "{refused}");
            assert!(!refused.contains("USB"), "{device:?}: {refused}");
        }
        assert!(settings.set.lock().unwrap().is_empty());
        // Said in Grace's conversation in a voice nobody recognised.
        let (follow_up, _her_turn) = {
            use pond_core::shared::domain::orchestration::DelegationAuthority;
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let grace = ProfileScope::Owner("grace".into());
            let turn = DelegationAuthority::for_turn("s", grace, ["giap-device__set_audio"])
                .with_unknown_follow_up(true);
            let lease = turns.publish("engine-1", turn, Default::default());
            let server = server
                .clone()
                .with_registries(turns, Arc::new(ChildSessionRegistry::new()));
            (server, lease)
        };
        let refused = in_a_turn(follow_up.clone(), Some("the USB speaker")).await;
        assert!(refused.contains("Say the wake word"), "{refused}");
        assert!(settings.set.lock().unwrap().is_empty());
        let heard = in_a_turn(follow_up, None).await;
        assert!(heard.contains("USB PnP Audio Device"), "{heard}");
        let mut a_members = server.clone();
        a_members.asker = crate::asker::fakes::asked_by(Role::Member).await;
        let heard = in_a_turn(a_members, None).await;
        assert!(heard.contains("USB PnP Audio Device"), "{heard}");
        let switched = ask("speaker", Some("the USB speaker")).await;
        assert!(
            switched.starts_with("The speaker is now USB PnP Audio Device (pinned"),
            "{switched}"
        );
        assert_eq!(
            *settings.set.lock().unwrap(),
            [(
                "audio_output_device".to_string(),
                "sysdefault:CARD=Device".to_string()
            )]
        );
        assert_eq!(*settings.marked.lock().unwrap(), ["audio_output_device"]);
        let unknown = ask("speaker", Some("the headphones")).await;
        assert!(
            unknown.starts_with("No speaker called 'the headphones'."),
            "{unknown}"
        );
        let off = ask("microphone", Some("USB")).await;
        assert!(off.contains("off in Settings"), "{off}");
    }

    #[tokio::test]
    async fn load_skill_returns_full_content() {
        let server = test_server_with_skill();
        let ctx = make_ctx(server.clone()).await;
        let result = server
            .load_skill(
                ctx,
                Parameters(LoadSkillParams {
                    name: "morning-briefing".to_string(),
                }),
            )
            .await
            .unwrap();
        let text = tool_text(&result);
        assert!(text.contains("Summarizes the day each morning."));
        assert!(text.contains("Read the calendar and weather, then summarize."));
    }

    #[tokio::test]
    async fn a_visitors_turn_reads_what_a_skill_is_for_and_not_what_it_says() {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        for from_visitor in [true, false] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "s",
                ProfileScope::Owner("ada".into()),
                ["giap-device__load_skill"],
            )
            .with_visitor(from_visitor);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let server = test_server_with_skill()
                .with_registries(turns, Arc::new(ChildSessionRegistry::new()));
            let mut ctx = make_ctx(server.clone()).await;
            ctx.meta = crate::session_meta::fakes::meta();
            let listed = server.list_skills(ctx.clone()).await.unwrap();
            assert!(tool_text(&listed).contains("morning-briefing"));

            let name = "morning-briefing".to_string();
            let loaded = server
                .load_skill(ctx, Parameters(LoadSkillParams { name }))
                .await
                .unwrap();
            let text = tool_text(&loaded);
            assert!(text.contains("Summarizes the day each morning."), "{text}");
            assert_eq!(
                text.contains("Read the calendar and weather"),
                !from_visitor,
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn load_skill_missing_returns_dead_end_with_suggestion() {
        let server = test_server_with_skill();
        let ctx = make_ctx(server.clone()).await;
        let result = server
            .load_skill(
                ctx,
                Parameters(LoadSkillParams {
                    name: "morning-brief".to_string(),
                }),
            )
            .await
            .unwrap();
        let text = tool_text(&result);
        assert!(text.contains("Did you mean: morning-briefing?"));
    }

    #[tokio::test]
    async fn list_skills_includes_description() {
        let server = test_server_with_skill();
        let ctx = make_ctx(server.clone()).await;
        let result = server.list_skills(ctx).await.unwrap();
        let text = tool_text(&result);
        assert!(text.contains("morning-briefing: Summarizes the day each morning."));
    }

    struct OneDeviceInKitchen;
    #[async_trait]
    impl DeviceRegistry for OneDeviceInKitchen {
        async fn register(&self, _: RegisterDeviceRequest) -> anyhow::Result<Device> {
            unimplemented!()
        }
        async fn list_devices(&self) -> anyhow::Result<Vec<Device>> {
            Ok(vec![Device {
                id: "d1".into(),
                name: "Lamp".into(),
                device_type: "light".into(),
                hostname: None,
                ip_address: None,
                capabilities: vec![],
                registered_at: String::new(),
                last_seen: None,
                is_online: true,
                room_id: Some("room-1".into()),
            }])
        }
        async fn get_device(&self, _: &str) -> anyhow::Result<Option<Device>> {
            Ok(None)
        }
        async fn unregister(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn heartbeat(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct OneRoomNamedKitchen;
    #[async_trait]
    impl RoomRegistry for OneRoomNamedKitchen {
        async fn create(
            &self,
            _: &str,
        ) -> anyhow::Result<pond_core::user_data::ports::room_registry::Room> {
            unimplemented!()
        }
        async fn list_rooms(
            &self,
        ) -> anyhow::Result<Vec<pond_core::user_data::ports::room_registry::Room>> {
            Ok(vec![pond_core::user_data::ports::room_registry::Room {
                id: "room-1".into(),
                name: "Kitchen".into(),
                created_at: String::new(),
            }])
        }
        async fn get_room(
            &self,
            _: &str,
        ) -> anyhow::Result<Option<pond_core::user_data::ports::room_registry::Room>> {
            Ok(None)
        }
        async fn rename(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn list_registered_devices_resolves_room_id_to_name() {
        let server = DeviceMcpServer::new(
            Arc::new(OneDeviceInKitchen),
            Arc::new(OneRoomNamedKitchen),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            Arc::new(StubSettings),
            Arc::new(StubSkills),
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
        );
        let ctx = make_ctx(server.clone()).await;
        let result = server.list_registered_devices(ctx).await.unwrap();
        let text = tool_text(&result);
        assert!(
            text.contains("\"room\":\"Kitchen\""),
            "expected a resolved room name in the hint JSON, got: {text}"
        );
    }

    /// What `list_registered_devices` answers the turn `sched-lights-...`, on a pond holding the
    /// household's schedule `lights`: one the scheduler started, or a chat somebody named so.
    async fn listed_for_a_guest_turn(unattended: bool, made_by_a_guest: bool) -> String {
        use crate::schedule::private_reminder_tests::Stored;
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        let profiles =
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new());
        let mut ids = Vec::new();
        for name in ["Jerry", "Ada"] {
            let member = CreateProfileRequest {
                display_name: name.into(),
                avatar_emoji: "duck".into(),
            };
            ids.push(profiles.create(member).await.unwrap().id);
        }
        profiles.set_role(&ids[1], Role::Guest, None).await.unwrap();
        let maker = made_by_a_guest.then(|| ids[1].as_str());
        let schedule = crate::device_control::tests::schedule("lights", maker);
        let turns = Arc::new(TurnAuthorityRegistry::new());
        let mut server = DeviceMcpServer::new(
            Arc::new(OneDeviceInKitchen),
            Arc::new(OneRoomNamedKitchen),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            Arc::new(StubSettings),
            Arc::new(StubSkills),
            profiles,
        )
        .with_registries(turns.clone(), Arc::new(ChildSessionRegistry::new()));
        server.asker.scheduler =
            crate::Dep::Fixed(Some(Arc::new(Stored(std::sync::Mutex::new(vec![
                schedule,
            ])))));
        let _lease = turns.publish(
            "engine-1",
            DelegationAuthority::for_turn(
                "sched-lights-1794700000",
                ProfileScope::Guest,
                ["giap-device__list_registered_devices"],
            )
            .started_unattended(unattended),
            Default::default(),
        );
        let mut ctx = make_ctx(server.clone()).await;
        ctx.meta.0.insert(
            crate::session_meta::SESSION_ID_META_KEY.to_string(),
            serde_json::json!("engine-1"),
        );
        tool_text(&server.list_registered_devices(ctx).await.unwrap())
    }

    #[tokio::test]
    async fn a_chat_named_like_a_schedules_run_is_told_only_of_guest_devices() {
        assert_eq!(
            listed_for_a_guest_turn(false, false).await,
            "No devices are available to a guest here."
        );
    }

    #[tokio::test]
    async fn a_schedules_run_is_told_of_what_whoever_made_it_may_use() {
        let households = listed_for_a_guest_turn(true, false).await;
        assert!(households.contains("Kitchen"), "{households}");
        assert_eq!(
            listed_for_a_guest_turn(true, true).await,
            "No devices are available to a guest here."
        );
    }

    /// Jerry lives alone; "gone" was a guest whose timer is still set.
    #[tokio::test]
    async fn a_run_is_told_only_of_the_devices_its_maker_may_use() {
        use crate::device_control::tests::schedule;
        use crate::schedule::private_reminder_tests::Stored;
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        for (id, maker, told) in [
            ("lights", None, true),
            ("lights", Some("gone"), true),
            ("timer-5f1c", None, true),
            ("timer-5f1c", Some("gone"), false),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let mut server = DeviceMcpServer::new(
                Arc::new(OneDeviceInKitchen),
                Arc::new(OneRoomNamedKitchen),
                Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
                Arc::new(
                    pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess,
                ),
                Arc::new(StubSettings),
                Arc::new(StubSkills),
                Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
            )
            .with_registries(turns.clone(), Arc::new(ChildSessionRegistry::new()));
            let stored = Stored(std::sync::Mutex::new(vec![schedule(id, maker)]));
            server.asker.scheduler = crate::Dep::Fixed(Some(Arc::new(stored)));
            let _lease = turns.publish(
                "engine-run",
                DelegationAuthority::for_turn(
                    format!("sched-{id}-1794700000"),
                    ProfileScope::Household,
                    ["giap-device__list_registered_devices"],
                )
                .started_unattended(true),
                Default::default(),
            );
            let mut ctx = make_ctx(server.clone()).await;
            ctx.meta.0.insert(
                crate::session_meta::SESSION_ID_META_KEY.to_string(),
                serde_json::json!("engine-run"),
            );

            let text = tool_text(&server.list_registered_devices(ctx).await.unwrap());

            assert_eq!(text.contains("Kitchen"), told, "{id} {maker:?}: {text}");
        }
    }

    /// An invited guest has a profile, and is told of the devices they were given and no others.
    #[tokio::test]
    async fn an_invited_guest_is_told_only_of_the_devices_they_were_given() {
        use pond_core::user_data::domain::profile::CreateProfileRequest;

        struct Given(std::collections::HashSet<String>);
        #[async_trait]
        impl GuestDeviceAccess for Given {
            async fn allow(&self, _: &str, _: &str) -> anyhow::Result<()> {
                Ok(())
            }
            async fn revoke(&self, _: &str, _: &str) -> anyhow::Result<()> {
                Ok(())
            }
            async fn allowed_devices(
                &self,
                _: &str,
            ) -> anyhow::Result<std::collections::HashSet<String>> {
                Ok(self.0.clone())
            }
        }

        let profiles =
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new());
        let mut ids = Vec::new();
        for name in ["Jerry", "Ada"] {
            let member = CreateProfileRequest {
                display_name: name.into(),
                avatar_emoji: "duck".into(),
            };
            ids.push(profiles.create(member).await.unwrap().id);
        }
        profiles.set_role(&ids[1], Role::Guest, None).await.unwrap();
        let device = OneDeviceInKitchen.list_devices().await.unwrap().remove(0);

        for (member, given, told) in [
            (&ids[0], None, true),
            (&ids[1], None, false),
            (&ids[1], Some(device.id.clone()), true),
        ] {
            let server = DeviceMcpServer::new(
                Arc::new(OneDeviceInKitchen),
                Arc::new(OneRoomNamedKitchen),
                Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
                Arc::new(Given(given.into_iter().collect())),
                Arc::new(StubSettings),
                Arc::new(StubSkills),
                profiles.clone(),
            );
            let mut ctx = make_ctx(server.clone()).await;
            ctx.extensions.insert(ProfileScope::Owner(member.clone()));
            let text = tool_text(&server.list_registered_devices(ctx).await.unwrap());
            assert_eq!(text.contains(&device.name), told, "{text}");
        }
    }

    struct PairedPhoneRegistry;
    #[async_trait]
    impl DeviceRegistry for PairedPhoneRegistry {
        async fn register(&self, _: RegisterDeviceRequest) -> anyhow::Result<Device> {
            unimplemented!()
        }
        async fn list_devices(&self) -> anyhow::Result<Vec<Device>> {
            Ok(vec![Device {
                id: "phone-1".into(),
                name: "Brian's A57".into(),
                device_type: "gotg".into(),
                hostname: None,
                ip_address: None,
                capabilities: vec!["speak".into()],
                registered_at: "2026-01-01T00:00:00Z".into(),
                last_seen: None,
                is_online: true,
                room_id: Some("living-room".into()),
            }])
        }
        async fn get_device(&self, _: &str) -> anyhow::Result<Option<Device>> {
            Ok(None)
        }
        async fn unregister(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn heartbeat(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_paired_phone_is_listed_as_the_companion_phone_not_its_type_code() {
        let server = DeviceMcpServer::new(
            Arc::new(PairedPhoneRegistry),
            Arc::new(OneRoomNamedKitchen),
            Arc::new(pond_core::user_data::mocks::mock_guest_room_access::MockGuestRoomAccess),
            Arc::new(pond_core::user_data::mocks::mock_guest_device_access::MockGuestDeviceAccess),
            Arc::new(StubSettings),
            Arc::new(StubSkills),
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new()),
        );
        let ctx = make_ctx(server.clone()).await;
        let text = tool_text(&server.list_registered_devices(ctx).await.unwrap());
        assert!(
            text.contains("Brian's A57 (phone running the Goose On The Go companion app)"),
            "{text}"
        );
        assert!(!text.contains("(gotg)"), "{text}");
    }

    /// A lock and a member's phone in the kitchen, and a dashboard nobody placed.
    struct PhoneLockAndDashboard;
    #[async_trait]
    impl DeviceRegistry for PhoneLockAndDashboard {
        async fn register(&self, _: RegisterDeviceRequest) -> anyhow::Result<Device> {
            unimplemented!()
        }
        async fn list_devices(&self) -> anyhow::Result<Vec<Device>> {
            let device = |id: &str, name: &str, device_type: &str, room: Option<&str>| Device {
                id: id.into(),
                name: name.into(),
                device_type: device_type.into(),
                hostname: None,
                ip_address: None,
                capabilities: vec![],
                registered_at: "2026-12-01T22:30:00+00:00".into(),
                last_seen: Some((Utc::now() - chrono::Duration::minutes(3 * 60 + 5)).to_rfc3339()),
                is_online: false,
                room_id: room.map(str::to_string),
            };
            Ok(vec![
                device("lock-1", "Front door", "lock", Some("room-1")),
                device("phone-1", "Jerry's phone", "gotg", Some("room-1")),
                device("dash-1", "Kitchen screen", "desktop", None),
            ])
        }
        async fn get_device(&self, _: &str) -> anyhow::Result<Option<Device>> {
            Ok(None)
        }
        async fn unregister(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn heartbeat(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct NairobiSettings;
    #[async_trait]
    impl SettingsRepository for NairobiSettings {
        async fn get(&self) -> anyhow::Result<Settings> {
            Ok(Settings {
                timezone: "Africa/Nairobi".into(),
                ..Settings::default()
            })
        }
        async fn update(&self, _: &Settings) -> anyhow::Result<()> {
            Ok(())
        }
        async fn get_key(&self, _: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        async fn set_key(&self, _: &str, _: String) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct KitchenOpenToGuests;
    #[async_trait]
    impl GuestRoomAccess for KitchenOpenToGuests {
        async fn set_guest_accessible(&self, _: &str, _: bool) -> anyhow::Result<()> {
            Ok(())
        }
        async fn accessible_room_ids(&self) -> anyhow::Result<std::collections::HashSet<String>> {
            Ok(["room-1".to_string()].into())
        }
        async fn is_guest_accessible(&self, room: &str) -> anyhow::Result<bool> {
            Ok(room == "room-1")
        }
    }

    struct GivenLockAndPhone;
    #[async_trait]
    impl GuestDeviceAccess for GivenLockAndPhone {
        async fn allow(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn revoke(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn allowed_devices(
            &self,
            _: &str,
        ) -> anyhow::Result<std::collections::HashSet<String>> {
            Ok(["lock-1".to_string(), "phone-1".to_string()].into())
        }
    }

    /// Jerry, a member, and Ada, a guest, in a home holding [`PhoneLockAndDashboard`].
    async fn home_with_a_phone() -> (DeviceMcpServer, String, String) {
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        let profiles =
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new());
        let mut ids = Vec::new();
        for name in ["Jerry", "Ada"] {
            let member = CreateProfileRequest {
                display_name: name.into(),
                avatar_emoji: "duck".into(),
            };
            ids.push(profiles.create(member).await.unwrap().id);
        }
        profiles.set_role(&ids[1], Role::Guest, None).await.unwrap();
        let server = DeviceMcpServer::new(
            Arc::new(PhoneLockAndDashboard),
            Arc::new(OneRoomNamedKitchen),
            Arc::new(KitchenOpenToGuests),
            Arc::new(GivenLockAndPhone),
            Arc::new(NairobiSettings),
            Arc::new(StubSkills),
            profiles,
        );
        let ada = ids.remove(1);
        (server, ids.remove(0), ada)
    }

    async fn listed_for(server: &DeviceMcpServer, scope: ProfileScope) -> String {
        let mut ctx = make_ctx(server.clone()).await;
        ctx.extensions.insert(scope);
        tool_text(&server.list_registered_devices(ctx).await.unwrap())
    }

    #[tokio::test]
    async fn a_quiet_device_is_listed_with_when_it_was_last_online() {
        let (server, jerry, _) = home_with_a_phone().await;
        let nairobi = zone("Africa/Nairobi");
        let hours_ago = || {
            let seen = Utc::now() - chrono::Duration::minutes(3 * 60 + 5);
            crate::format::home_stamp(seen, nairobi)
        };
        // The minute may turn while the list is read.
        let before = hours_ago();
        let text = listed_for(&server, ProfileScope::Owner(jerry)).await;
        let after = hours_ago();
        for said in ["offline, last seen", "not open, last open"] {
            assert!(
                [&before, &after]
                    .iter()
                    .any(|at| text.contains(&format!("{said} 3 hours ago ({at})"))),
                "{said} {before}: {text}"
            );
        }
    }

    #[test]
    fn a_device_never_seen_says_since_when() {
        let nairobi = zone("Africa/Nairobi");
        let mut lock = Device {
            id: "lock-1".into(),
            name: "Front door".into(),
            device_type: "lock".into(),
            hostname: None,
            ip_address: None,
            capabilities: vec![],
            registered_at: "2026-12-01T22:30:00+00:00".into(),
            last_seen: None,
            is_online: false,
            room_id: None,
        };
        // Half past ten in the evening UTC is the next day at home.
        assert_eq!(
            presence(&lock, Utc::now(), nairobi),
            "offline, never seen since it was added on 2026-12-02"
        );
        lock.last_seen = Some("whenever".into());
        assert_eq!(presence(&lock, Utc::now(), nairobi), "offline");
        lock.is_online = true;
        assert_eq!(presence(&lock, Utc::now(), nairobi), "online");
    }

    #[tokio::test]
    async fn the_card_carries_last_seen() {
        let (server, jerry, _) = home_with_a_phone().await;
        let text = listed_for(&server, ProfileScope::Owner(jerry)).await;
        assert!(text.contains("\"last_seen\":\"20"), "{text}");
        assert!(
            text.contains("\"registered_at\":\"2026-12-01T22:30:00+00:00\""),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_guest_is_not_told_of_a_members_phone_in_chat() {
        let (server, jerry, ada) = home_with_a_phone().await;
        // A voice nobody knows, with the phone in an open room; and a guest given that phone.
        for scope in [ProfileScope::Guest, ProfileScope::Owner(ada)] {
            let text = listed_for(&server, scope.clone()).await;
            assert!(text.contains("Front door"), "{scope:?}: {text}");
            assert!(!text.contains("Jerry's phone"), "{scope:?}: {text}");
            assert!(!text.contains("Kitchen screen"), "{scope:?}: {text}");
        }
        let members = listed_for(&server, ProfileScope::Owner(jerry)).await;
        for name in ["Front door", "Jerry's phone", "Kitchen screen"] {
            assert!(members.contains(name), "{members}");
        }
    }
}
