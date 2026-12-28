//! System MCP server: the household's profile and home, time, system info, notifications, shell
//! and file I/O. It depends on the settings and the members, for the profile; see
//! [`init_system_deps`].

use pond_core::prompts::ProfileContext;
use pond_core::shared::services::turn_authority::TurnAuthorityRegistry;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::ports::settings::SettingsRepository;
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
use std::sync::{Arc, OnceLock};

// ── Parameter structs ──────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SystemInfoParams {
    /// "all" | "memory" | "disk" | "os"; default "all"
    pub category: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct NotifyParams {
    /// A few words heading it, e.g. "Laundry".
    pub title: String,
    /// What to tell them, in a sentence.
    pub body: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ShellCommandParams {
    /// Allow-listed command name only, no args
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ReadFileParams {
    /// Absolute path
    pub path: String,
    pub max_lines: Option<usize>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct WriteFileParams {
    /// Absolute path
    pub path: String,
    pub content: String,
    /// true = append, default overwrite
    #[serde(default)]
    pub append: bool,
}

// ── MCP server ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct SystemMcpServer {
    #[allow(dead_code)] // accessed by rmcp's generated tool_handler code
    tool_router: ToolRouter<Self>,
    /// The household's settings, for `get_user_profile`. `None` where no binary installed them.
    settings_repo: Option<Arc<dyn SettingsRepository + Send + Sync>>,
    /// The members, to name whichever of them is asking.
    members: Option<Arc<dyn ProfileRepository + Send + Sync>>,
}

#[tool_router]
impl SystemMcpServer {
    /// Every tool this server exposes, without constructing it (`tool_router()` is private).
    pub(crate) fn tool_defs() -> Vec<rmcp::model::Tool> {
        Self::tool_router().list_all()
    }

    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
            settings_repo: None,
            members: None,
        }
    }

    /// A server that can answer `get_user_profile` from these settings and members.
    pub fn with_household(
        settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
        members: Arc<dyn ProfileRepository + Send + Sync>,
    ) -> Self {
        Self {
            settings_repo: Some(settings_repo),
            members: Some(members),
            ..Self::new()
        }
    }

    #[tool(
        description = "User's name, assistant name, time zone, and home: where the Pond is. \
                       Answers 'where am I' unless the turn says where the phone is."
    )]
    async fn get_user_profile(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        // Here, not in giap-device: system is a core group, loaded in every conversation, and
        // "where is home?" or "what is my name?" is no question about smart-home devices.
        let Some(settings_repo) = &self.settings_repo else {
            return Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "the household's profile is not available on this server",
                None,
            ));
        };
        let settings = settings_repo.get().await.map_err(|e| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("Settings error: {}", e),
                None,
            )
        })?;
        let user = who_is_asking(
            &settings.user_name,
            &ctx.meta,
            None,
            self.members.as_deref(),
        )
        .await;
        let text = profile_text(&settings, &user);
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    #[tool(description = "Get current date, time, and timezone.")]
    async fn get_current_time(
        &self,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let zone = match &self.settings_repo {
            Some(repo) => repo.get().await.ok().map(|s| s.timezone),
            None => None,
        };
        let (text, ui_data) = time_now(chrono::Utc::now(), zone.as_deref());
        Ok(crate::format::with_card(text, "time", &ui_data))
    }

    #[tool(description = "Get system info: OS, hostname, memory, and disk usage.")]
    async fn get_system_info(
        &self,
        _ctx: RequestContext<RoleServer>,
        params: Parameters<SystemInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        use sysinfo::{Disks, System};

        // Any other word ("cpu", "storage", "everything") shows it all rather than nothing.
        let asked = params
            .0
            .category
            .as_deref()
            .unwrap_or("all")
            .trim()
            .to_lowercase();
        let category = match asked.as_str() {
            "os" | "memory" | "disk" => asked.as_str(),
            _ => "all",
        };
        let mut sections: Vec<String> = Vec::new();

        let show_os = category == "all" || category == "os";
        let show_memory = category == "all" || category == "memory";
        let show_disk = category == "all" || category == "disk";

        if show_os {
            let host = System::host_name().unwrap_or_else(|| "unknown".to_string());
            let os_name = System::name().unwrap_or_else(|| "unknown".to_string());
            let os_version = System::os_version().unwrap_or_else(|| "unknown".to_string());
            let kernel = System::kernel_version().unwrap_or_else(|| "unknown".to_string());
            let arch = System::cpu_arch();
            let uptime_secs = System::uptime();
            let hours = uptime_secs / 3600;
            let minutes = (uptime_secs % 3600) / 60;
            sections.push(format!(
                "OS: {} {}\nKernel: {}\nArchitecture: {}\nHostname: {}\nUptime: {}h {}m",
                os_name, os_version, kernel, arch, host, hours, minutes,
            ));
        }

        if show_memory {
            let mut sys = System::new();
            sys.refresh_memory();
            let total_gb = sys.total_memory() as f64 / 1_073_741_824.0;
            let used_gb = sys.used_memory() as f64 / 1_073_741_824.0;
            let available_gb = sys.available_memory() as f64 / 1_073_741_824.0;
            sections.push(format!(
                "Memory: {:.1} GB used / {:.1} GB total ({:.1} GB available)",
                used_gb, total_gb, available_gb,
            ));
        }

        if show_disk {
            let disks = Disks::new_with_refreshed_list();
            let mut disk_lines: Vec<String> = Vec::new();
            for disk in disks.list() {
                let mount = disk.mount_point().to_string_lossy();
                let total_gb = disk.total_space() as f64 / 1_073_741_824.0;
                let avail_gb = disk.available_space() as f64 / 1_073_741_824.0;
                let used_gb = total_gb - avail_gb;
                disk_lines.push(format!(
                    "  {} — {:.1} GB used / {:.1} GB total ({:.1} GB free)",
                    mount, used_gb, total_gb, avail_gb,
                ));
            }
            if disk_lines.is_empty() {
                disk_lines.push("  No disks detected.".to_string());
            }
            sections.push(format!("Disks:\n{}", disk_lines.join("\n")));
        }

        let os_name = sysinfo::System::name().unwrap_or_else(|| "unknown".to_string());
        let arch = sysinfo::System::cpu_arch();
        let mut sys_mem = sysinfo::System::new();
        sys_mem.refresh_memory();
        let total_gb = sys_mem.total_memory() as f64 / 1_073_741_824.0;
        let ui_data = serde_json::json!({
            "platform": os_name,
            "arch": arch,
            "memory_total": format!("{:.0} GB", total_gb),
            "cpu": sysinfo::System::host_name().unwrap_or_else(|| "unknown".to_string()),
        });
        Ok(crate::format::with_card(
            sections.join("\n\n"),
            "system",
            &ui_data,
        ))
    }

    #[tool(description = "Send a desktop popup notification to the user.")]
    async fn send_notification(
        &self,
        _ctx: RequestContext<RoleServer>,
        params: Parameters<NotifyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let title = params.0.title;
        let body = params.0.body;

        // Local desktop popup — best-effort (a headless server has no display).
        if let Err(e) = notify_rust::Notification::new()
            .summary(&title)
            .body(&body)
            .appname("Goose in a Pond")
            .show()
        {
            tracing::debug!("desktop notification unavailable: {e}");
        }

        // Also push to connected phones over the foreground stream, if a sender is wired.
        let mut reached_devices = false;
        if let Some(sender) = crate::notification_sender() {
            let notification = pond_core::mcp::ports::notification::Notification {
                id: uuid::Uuid::new_v4().to_string(),
                target: "broadcast".to_string(),
                category: "info".to_string(),
                title: title.clone(),
                body: body.clone(),
                timestamp: chrono::Utc::now().to_rfc3339(),
                data: None,
            };
            match sender.broadcast(notification).await {
                Ok(()) => reached_devices = true,
                Err(e) => tracing::warn!(error = %e, "failed to push notification to devices"),
            }
        }

        Ok(CallToolResult::success(vec![ContentBlock::text(format!(
            "Notification sent: \"{}\" — {}{}",
            title,
            body,
            if reached_devices {
                " (also pushed to connected devices)"
            } else {
                ""
            },
        ))]))
    }
}

impl Default for SystemMcpServer {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_handler]
impl ServerHandler for SystemMcpServer {
    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2024_11_05)
            .with_server_info(Implementation::new(
                "giap-system",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "GIAP System MCP server — the household's profile and home, time, system info, \
                 notifications, shell, and file I/O.\n\n\
                 Tools: get_user_profile (name, time zone, home: where the Pond is), get_current_time, get_system_info (OS/memory/disk), send_notification \
                 (desktop popup), run_shell_command (sandboxed allow-list), read_file (with line \
                 limit), write_file (with append mode).\n\n\
                 Shell commands are limited to a safe allow-list with a 10-second timeout. \
                 File operations reject path traversal and require absolute paths.",
            )
    }
}

/// The clock at `now` as words for the model and fields for the card, on the household's `zone`,
/// else this machine's: a pond whose host runs on UTC still answers in household time.
fn time_now(now: chrono::DateTime<chrono::Utc>, zone: Option<&str>) -> (String, serde_json::Value) {
    use chrono::Offset;
    let (clock, date, offset_secs, offset_iso, place) =
        match zone.and_then(|z| z.trim().parse::<chrono_tz::Tz>().ok()) {
            Some(tz) => {
                let local = now.with_timezone(&tz);
                (
                    local.format("%H:%M").to_string(),
                    local.format("%A %-d %B %Y").to_string(),
                    local.offset().fix().local_minus_utc(),
                    local.format("%:z").to_string(),
                    Some(crate::format::zone_place(tz.name())),
                )
            }
            None => {
                let local = now.with_timezone(&chrono::Local);
                (
                    local.format("%H:%M").to_string(),
                    local.format("%A %-d %B %Y").to_string(),
                    local.offset().local_minus_utc(),
                    local.format("%:z").to_string(),
                    None,
                )
            }
        };
    let offset = crate::format::utc_offset_label(offset_secs);
    let zone_words = match &place {
        Some(place) => format!("{place} ({offset})"),
        None => offset.clone(),
    };
    let text = format!("Time: {clock} | Date: {date} | Time zone: {zone_words}");
    let card = serde_json::json!({
        "time": clock,
        "timezone": place.unwrap_or(offset),
        "date": date,
        "utc_offset": offset_iso,
    });
    (text, card)
}

// ── Spawn function for Goose builtin registry ──────────────────────────────

use tokio::io::DuplexStream;

static SYSTEM_DEPS: OnceLock<SystemDeps> = OnceLock::new();

struct SystemDeps {
    settings: Arc<dyn SettingsRepository + Send + Sync>,
    members: Arc<dyn ProfileRepository + Send + Sync>,
}

/// Who a visitor's turn is told is asking, when nobody here is linked to their phone.
const A_VISITOR: &str = "not known (a guest, or a phone linked to nobody here)";
/// Who a locked phone's turn is told is asking, the main member's own phone too: nothing says who
/// holds it.
const A_LOCKED_PHONE: &str = "not known (the phone that asked is locked)";
/// A turn of one member's whose name cannot be read.
const A_MEMBER_UNREAD: &str = "not known (their profile could not be read)";

/// The name of whoever is asking. The settings hold the main member's name and nobody else's, so
/// it is the answer only for a turn no phone sent: a voice in the room, or a run with nobody
/// present. `turns` as in [`turn_scope`](crate::session_meta::turn_scope).
async fn who_is_asking(
    main_member: &str,
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
    members: Option<&(dyn ProfileRepository + Send + Sync)>,
) -> String {
    if crate::session_meta::turn_is_from_a_locked_phone(meta, turns.clone()) {
        return A_LOCKED_PHONE.to_string();
    }
    let Some(asking) = crate::session_meta::turn_member(meta, turns.clone()) else {
        return match crate::session_meta::turn_is_a_visitors(meta, turns) {
            true => A_VISITOR.to_string(),
            false => main_member.to_string(),
        };
    };
    let found = match members {
        Some(members) => members.get(&asking).await,
        None => Err(anyhow::anyhow!("no member store is installed")),
    };
    // Named as the turn's own context names them, so the two never disagree.
    let name = match found {
        Ok(found) => found.and_then(|member| {
            ProfileContext::of_member(&member.display_name, &member.preferences, Vec::new())
                .speaker_name
        }),
        Err(e) => {
            tracing::warn!(error = %e, member = %asking, "could not read who is asking");
            None
        }
    };
    name.unwrap_or_else(|| A_MEMBER_UNREAD.to_string())
}

/// The profile as the model reads it; `user` is who is asking.
fn profile_text(settings: &pond_core::user_data::domain::settings::Settings, user: &str) -> String {
    // The location service falls back to the time zone, so this is usually a place.
    let resolved = pond_core::user_data::services::location::resolve(settings);
    let location = resolved.describe().unwrap_or("unknown").to_string();
    let source_note = match settings.weather_location_source.as_str() {
        "device" => "phone's location (verified, not guessed)",
        "manual" => "pinned coordinates (verified, not guessed)",
        "lookup" => "configured place name",
        _ => match resolved.origin {
            pond_core::user_data::services::location::Origin::Configured => "configured place name",
            pond_core::user_data::services::location::Origin::Timezone => "inferred from timezone",
            pond_core::user_data::services::location::Origin::Unknown => "unknown",
        },
    };
    format!(
        "User: {}\nAssistant name: {}\nTimezone: {}\nHome (where the Pond is): {}\nHome location source: {}",
        user, settings.assistant_name, settings.timezone, location, source_note,
    )
}

/// Give the system server the household's settings and members, for `get_user_profile`. Call once
/// at startup.
pub fn init_system_deps(
    settings: Arc<dyn SettingsRepository + Send + Sync>,
    members: Arc<dyn ProfileRepository + Send + Sync>,
) {
    let _ = SYSTEM_DEPS.set(SystemDeps { settings, members });
}

/// Spawn function compatible with Goose's `SpawnServerFn` type. Without [`init_system_deps`] the
/// server still starts, and only `get_user_profile` says the profile is not available.
pub fn spawn_system_server(reader: DuplexStream, writer: DuplexStream) {
    let server = match SYSTEM_DEPS.get() {
        Some(deps) => SystemMcpServer::with_household(deps.settings.clone(), deps.members.clone()),
        None => {
            tracing::warn!(
                "spawn_system_server called before init_system_deps; get_user_profile will not answer"
            );
            SystemMcpServer::default()
        }
    };
    crate::serve_builtin("giap-system", server, reader, writer);
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_constructs() {
        let _server = SystemMcpServer::new();
    }

    #[test]
    fn server_default() {
        let _server = SystemMcpServer::default();
    }

    /// The pond told Otieno he was Jerry: the settings name the main member only.
    #[tokio::test]
    async fn whoever_is_asking_is_named_and_never_as_the_main_member() {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        use pond_core::user_data::domain::profile::{CreateProfileRequest, ProfileScope};
        use pond_core::user_data::mocks::mock_profile::MockProfileRepository;

        let members = MockProfileRepository::new();
        let otieno = members
            .create(CreateProfileRequest {
                display_name: "Otieno".into(),
                avatar_emoji: String::new(),
            })
            .await
            .unwrap()
            .id;
        let owner = |id: &str| ProfileScope::Owner(id.to_string());
        for (scope, from_visitor, locked, named) in [
            (owner(&otieno), false, false, "Otieno"),
            // A guest with a profile, on their own phone.
            (owner(&otieno), true, false, "Otieno"),
            (owner("removed"), false, false, A_MEMBER_UNREAD),
            (ProfileScope::Guest, true, false, A_VISITOR),
            // A member's locked phone, whose turn is held as nobody's, and a guest's.
            (ProfileScope::Guest, false, true, A_LOCKED_PHONE),
            (ProfileScope::Guest, true, true, A_LOCKED_PHONE),
            // A voice nobody recognises, and a run with nobody present.
            (ProfileScope::Guest, false, false, "Jerry"),
            (ProfileScope::Household, false, false, "Jerry"),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "s",
                scope.clone(),
                ["giap-system__get_user_profile"],
            )
            .with_visitor(from_visitor)
            .with_device_locked(locked);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let meta = crate::session_meta::fakes::meta();
            let user = who_is_asking("Jerry", &meta, Some(turns), Some(&members)).await;
            assert_eq!(
                user, named,
                "{scope:?} visitor={from_visitor} locked={locked}"
            );
        }
    }

    #[test]
    fn the_profile_names_who_is_asking_and_where_home_is() {
        let settings = pond_core::user_data::domain::settings::Settings {
            user_name: "Jerry".into(),
            timezone: "Africa/Nairobi".into(),
            ..Default::default()
        };
        let text = profile_text(&settings, "Otieno");
        assert!(text.starts_with("User: Otieno\n"), "{text}");
        assert!(text.contains("Timezone: Africa/Nairobi"), "{text}");
        assert!(!text.contains("Jerry"), "{text}");
    }

    #[test]
    fn the_time_is_the_households_whatever_the_machines_zone() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-14T11:05:42Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let (text, card) = time_now(now, Some("Africa/Nairobi"));
        assert_eq!(
            text,
            "Time: 14:05 | Date: Saturday 14 November 2026 | Time zone: Nairobi (UTC+3)"
        );
        assert_eq!(card["time"], "14:05");
        assert_eq!(card["utc_offset"], "+03:00");
    }

    #[test]
    fn an_unreadable_zone_falls_back_to_the_machines_clock_by_its_offset() {
        let (text, _) = time_now(chrono::Utc::now(), Some("Not/AZone"));
        assert!(text.contains("Time zone: UTC"), "{text}");
    }
}
