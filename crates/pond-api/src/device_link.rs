//! Linking a paired dashboard to a household member, let in as a phone is when it pairs: on a
//! phone, or with the recovery PIN (`pond_core::user_data::domain::device_link`).
//!
//! `GET /devices/self/link` tells a dashboard whether it is waiting on a link and whom it may ask
//! (`GET /devices/self` already says whose it is); `POST /devices/self/link` asks to become a
//! member's; `GET /device-links` lists what the caller may answer; and
//! `POST /device-links/{id}/approve|decline` answers, from a device already attributed to that
//! member or to the main member. `POST /devices/self/link/recover` links it with the recovery PIN
//! instead, which stands for the main member's answer: it is the pairing lock's PIN, with the
//! pairing lock's count of wrong tries.

use std::sync::Arc;

use axum::{
    extract::{rejection::ExtensionRejection, ConnectInfo, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use chrono::{DateTime, Utc};
use pond_core::mcp::ports::notification::{MemberDelivery, Notification, OpenScreen};
use pond_core::security::ports::policy::Principal;
use pond_core::user_data::domain::device_link::{
    dashboards_to_retire, may_answer, DashboardRow, DeviceLinkRequest, LinkAnswer,
};
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::device_link::DeviceLinkRequests;
use pond_core::user_data::ports::device_registry::{Device, DESKTOP_DEVICE_TYPE};
use serde::Deserialize;
use serde_json::json;

use crate::AppState;

fn refuse(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

/// What answered a request the recovery PIN settled, where a phone's id otherwise stands.
const ANSWERED_BY_PIN: &str = "recovery_pin";

/// A refusal that is in the trace too: the dashboard shows the person a line, and this says why.
fn turned_away(device: &str, status: StatusCode, code: &'static str) -> Response {
    tracing::info!(
        target: "giap::trace",
        kind = "device_link_refused",
        device,
        reason = code,
        "a dashboard's link was refused"
    );
    refuse(status, code)
}

fn failed(what: &'static str, error: anyhow::Error) -> Response {
    tracing::warn!(%error, what, "a device link request failed");
    refuse(StatusCode::INTERNAL_SERVER_ERROR, "device_link_unavailable")
}

/// Built per request from the pool, as `routes::device_attribution` is.
fn links(state: &AppState) -> pond_infra::sqlite_device_link::SqliteDeviceLinkRequests {
    pond_infra::sqlite_device_link::SqliteDeviceLinkRequests::new(state.db.system.clone())
}

fn attribution(state: &AppState) -> pond_infra::sqlite_device_attribution::SqliteDeviceAttribution {
    pond_infra::sqlite_device_attribution::SqliteDeviceAttribution::new(state.db.system.clone())
}

/// The calling device, from its token alone; a caller with none (loopback bypass) has no device.
fn caller_device(principal: Option<&Extension<Principal>>) -> Result<String, Response> {
    principal
        .and_then(|Extension(p)| p.device_id.clone())
        .ok_or_else(|| refuse(StatusCode::FORBIDDEN, "not_a_paired_device"))
}

/// The household's members a device may be linked to: guests are not.
async fn linkable_members(state: &AppState) -> anyhow::Result<Vec<(String, String)>> {
    Ok(state
        .profile_repo
        .list()
        .await?
        .into_iter()
        .filter(|p| p.role != Role::Guest)
        .map(|p| (p.id, p.display_name))
        .collect())
}

fn name_in(members: &[(String, String)], id: &str) -> Option<String> {
    members
        .iter()
        .find(|(member, _)| member == id)
        .map(|(_, name)| name.clone())
}

/// `GET /devices/self/link`: whose this device is, any link it is waiting on, who else may accept
/// it and whether there is a PIN to use instead, and, while it is nobody's, the members it may ask
/// to become.
pub async fn link_status(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let device_id = match caller_device(principal.as_ref()) {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };
    let device = match state.device_registry.get_device(&device_id).await {
        Ok(Some(device)) => device,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "no_such_device"),
        Err(error) => return failed("device", error),
    };
    // Before whose it is: a yes closes the request and links the dashboard in one step, so an
    // answer landing between these two reads shows as linked. The other way round it would show
    // as neither, which the dashboard reads as declined.
    let waiting = match links(&state).open_requests(Utc::now()).await {
        Ok(open) => open.into_iter().find(|r| r.device_id == device_id),
        Err(error) => return failed("pending", error),
    };
    let owner = match attribution(&state).device_profile(&device_id).await {
        Ok(owner) => owner,
        Err(error) => return failed("owner", error),
    };
    let pending = waiting.filter(|_| owner.is_none());
    let members = match linkable_members(&state).await {
        Ok(members) => members,
        Err(error) => return failed("members", error),
    };
    let lock = match state.handshake.pairing_lock().await {
        Ok(lock) => lock,
        Err(error) => return failed("main member", error),
    };
    let name_of = |id: &str| name_in(&members, id);
    Json(json!({
        "device_id": device_id,
        "name": device.name,
        "device_type": device.device_type,
        "linked_to": owner.as_deref().map(|id| json!({ "id": id, "name": name_of(id) })),
        "pending": pending.map(|r| json!({
            "request_id": r.id,
            "profile_id": r.profile_id,
            "name": name_of(&r.profile_id),
            "expires_at": r.expires_at,
        })),
        "main_member": lock
            .owner_profile_id
            .as_deref()
            .map(|id| json!({ "id": id, "name": name_of(id) })),
        "has_recovery_pin": lock.has_recovery_pin,
        "members": if owner.is_none() {
            members.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>()
        } else {
            Vec::new()
        },
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct LinkBody {
    profile_id: String,
}

/// The notice for one of the people who may answer: content-free on the wire like every notice,
/// opening Devices on the phone. `whose` names the member when the reader is the main member
/// answering for them; `None` when the dashboard asks to become the reader's own.
fn link_notice(request: &DeviceLinkRequest, whose: Option<&str>) -> Notification {
    let mut fields = serde_json::Map::new();
    fields.insert("action".into(), json!("device_link"));
    fields.insert("request_id".into(), json!(request.id));
    // Somebody asked for this at the dashboard just now, and it lasts ten minutes: held for the
    // morning it would only ever lapse.
    fields.insert(
        pond_core::mcp::domain::notice_delivery::QUIET_PASS_KEY.into(),
        json!(true),
    );
    let device = &request.device_name;
    // An id each: the notice history keeps one row per id, and these are two notices.
    let (id, title, body) = match whose {
        None => (
            format!("device-link-{}", request.id),
            "A dashboard asks to be yours".to_string(),
            format!(
                "{device} wants to show your conversations. Approve it in Devices if it is you."
            ),
        ),
        Some(name) => (
            format!("device-link-{}-main", request.id),
            format!("A dashboard asks to be {name}'s"),
            format!(
                "{device} wants to show {name}'s conversations. {name} or you can approve or \
                 decline it in Devices."
            ),
        ),
    };
    Notification {
        id,
        target: String::new(),
        category: "action_required".to_string(),
        title,
        body,
        timestamp: Utc::now().to_rfc3339(),
        data: Some(OpenScreen::Devices.merged_into(fields)),
    }
}

/// The notice that the PIN linked a dashboard. An alert, as a new pairing by PIN is worth a look:
/// whoever typed it was not asked anything else. `whose` names the member when the reader is the
/// main member and the dashboard became somebody else's; `pin_keeper` names the main member when
/// the reader is somebody else, who cannot change the PIN themselves.
fn linked_with_pin_notice(
    request: &DeviceLinkRequest,
    whose: Option<&str>,
    pin_keeper: Option<&str>,
) -> Notification {
    // An id each, as `link_notice` gives.
    let (id, conversations) = match whose {
        None => (
            format!("device-link-{}-pin", request.id),
            "your conversations".to_string(),
        ),
        Some(name) => (
            format!("device-link-{}-pin-main", request.id),
            format!("{name}'s conversations"),
        ),
    };
    let change_pin = match pin_keeper {
        None => "change the PIN".to_string(),
        Some(name) => format!("ask {name} to change the PIN"),
    };
    Notification {
        id,
        target: String::new(),
        category: "alert".to_string(),
        title: "A dashboard was linked with the recovery PIN".to_string(),
        body: format!(
            "{} now shows {conversations}. If nobody in your household did this, remove it in \
             Devices and {change_pin}.",
            request.device_name
        ),
        timestamp: Utc::now().to_rfc3339(),
        data: Some(OpenScreen::Devices.data()),
    }
}

/// Whether any of `devices` is something to answer on: a dashboard is not. One whose type cannot
/// be read counts, since saying a member has no phone sends people away from asking them.
async fn any_phone(state: &AppState, devices: &[String]) -> bool {
    for id in devices {
        match state.device_registry.get_device(id).await {
            Ok(Some(device)) if device.device_type == DESKTOP_DEVICE_TYPE => {}
            _ => return true,
        }
    }
    false
}

/// Send one person their notice, and say how it went as the dashboard words it: `reached`,
/// `no_phone` or `failed`. A member whose only device is another dashboard has no phone to answer
/// on, though the notice was queued for that dashboard; one who has a phone that the notice did
/// not get to can still answer on it.
async fn tell(state: &AppState, profile_id: &str, notice: Notification) -> &'static str {
    let delivery = match &state.member_notifier {
        Some(notifier) => notifier.notify_member(profile_id, notice).await,
        None => MemberDelivery::Failed("no member notifier is wired".to_string()),
    };
    match delivery {
        MemberDelivery::Reached(devices) => {
            if any_phone(state, &devices).await {
                return "reached";
            }
            // Only their dashboards got it. The notifier names the devices it reached, not those
            // it missed, so whether they have a phone at all is asked here.
            match attribution(state).devices_for_profile(profile_id).await {
                Ok(owned) => {
                    if !any_phone(state, &owned).await {
                        return "no_phone";
                    }
                    tracing::warn!(
                        member = profile_id,
                        "a dashboard link notice reached the member's dashboards and not their phone"
                    );
                }
                Err(error) => tracing::warn!(
                    member = profile_id,
                    %error,
                    "a dashboard link notice reached no phone, and whether they have one is unknown"
                ),
            }
            "failed"
        }
        MemberDelivery::NoPhone => "no_phone",
        MemberDelivery::Failed(why) => {
            tracing::warn!(member = profile_id, %why, "a dashboard link notice was not delivered");
            "failed"
        }
    }
}

/// The calling dashboard, while it is nobody's, and the household's members, once `profile_id` is
/// one of them. Every way of linking starts here, so none can link what another refuses.
async fn unlinked_dashboard(
    state: &AppState,
    principal: Option<&Extension<Principal>>,
    profile_id: &str,
) -> Result<(Device, Vec<(String, String)>), Response> {
    let device_id = caller_device(principal)?;
    let device = match state.device_registry.get_device(&device_id).await {
        Ok(Some(device)) => device,
        Ok(None) => {
            return Err(turned_away(
                &device_id,
                StatusCode::NOT_FOUND,
                "no_such_device",
            ))
        }
        Err(error) => return Err(failed("device", error)),
    };
    // A phone becomes a member's when it pairs; only a dashboard is linked afterwards.
    if device.device_type != DESKTOP_DEVICE_TYPE {
        return Err(turned_away(
            &device_id,
            StatusCode::CONFLICT,
            "not_a_dashboard",
        ));
    }
    match attribution(state).device_profile(&device_id).await {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Err(turned_away(
                &device_id,
                StatusCode::CONFLICT,
                "already_linked",
            ))
        }
        Err(error) => return Err(failed("owner", error)),
    }
    let members = linkable_members(state)
        .await
        .map_err(|error| failed("members", error))?;
    if name_in(&members, profile_id).is_none() {
        return Err(turned_away(
            &device_id,
            StatusCode::BAD_REQUEST,
            "not_a_member",
        ));
    }
    Ok((device, members))
}

fn request_from(device: &Device, profile_id: &str) -> DeviceLinkRequest {
    DeviceLinkRequest::new(
        uuid::Uuid::new_v4().to_string(),
        device.id.clone(),
        device.name.clone(),
        profile_id.to_string(),
        Utc::now(),
    )
}

async fn main_member(state: &AppState) -> Result<Option<String>, Response> {
    state
        .handshake
        .pairing_lock()
        .await
        .map(|lock| lock.owner_profile_id)
        .map_err(|error| failed("main member", error))
}

/// `POST /devices/self/link` `{"profile_id": "..."}`: a dashboard nobody owns asks to become that
/// member's. That member's phones and the main member's are told, as for a phone that asks to
/// pair; nothing changes until one of them approves.
pub async fn request_link(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<LinkBody>,
) -> Response {
    let (device, members) =
        match unlinked_dashboard(&state, principal.as_ref(), &body.profile_id).await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    let main = match main_member(&state).await {
        Ok(main) => main,
        Err(refusal) => return refusal,
    };
    let request = request_from(&device, &body.profile_id);
    if let Err(error) = links(&state).open(&request).await {
        return failed("open", error);
    }
    let name = name_in(&members, &request.profile_id);
    let to_member = tell(&state, &request.profile_id, link_notice(&request, None)).await;
    let mut told = vec![json!({
        "profile_id": request.profile_id,
        "name": name,
        "delivery": to_member,
    })];
    let to_main = match main {
        Some(main) if main != request.profile_id => {
            let delivery = tell(&state, &main, link_notice(&request, name.as_deref())).await;
            told.push(json!({
                "profile_id": main,
                "name": name_in(&members, &main),
                "delivery": delivery,
            }));
            delivery
        }
        Some(_) => "same_person",
        None => "no_main_member",
    };
    tracing::info!(
        target: "giap::trace",
        kind = "device_link_requested",
        request = %request.id,
        device = %device.id,
        member = %request.profile_id,
        to_member,
        to_main,
        "a dashboard asked to become a member's"
    );
    Json(json!({
        "request_id": request.id,
        "expires_at": request.expires_at,
        "told": told,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct RecoverBody {
    profile_id: String,
    pin: String,
}

/// `POST /devices/self/link/recover` `{"profile_id", "pin"}`: the recovery PIN in place of the main
/// member's approval, as `POST /handshake/pairing-request/recover` is for a phone. The same PIN,
/// the same tries and the same answers; and only from the home network, as pairing is.
pub async fn recover(
    State(state): State<Arc<AppState>>,
    peer: Result<ConnectInfo<std::net::SocketAddr>, ExtensionRejection>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<RecoverBody>,
) -> Response {
    if let Err(refusal) = crate::network::require_lan(peer.ok()) {
        return refusal.into_response();
    }
    // Before the PIN: a try is not spent on a link that could never be made.
    let (device, members) =
        match unlinked_dashboard(&state, principal.as_ref(), &body.profile_id).await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    let main = match main_member(&state).await {
        Ok(Some(main)) => main,
        // The PIN speaks for the main member; with nobody in the seat it speaks for nobody.
        Ok(None) => return turned_away(&device.id, StatusCode::CONFLICT, "no_main_member"),
        Err(refusal) => return refusal,
    };
    let checked = match state.handshake.verify_recovery_pin(&body.pin).await {
        Ok(checked) => checked,
        Err(error) => return failed("recovery pin", error),
    };
    if let Some(refusal) = crate::pairing_lock::pin_refusal(checked, "device_link") {
        return refusal;
    }
    // A request of its own, so the PIN leaves the record a phone's answer does. Opening it closes
    // whatever this dashboard was waiting on.
    let request = request_from(&device, &body.profile_id);
    if let Err(error) = links(&state).open(&request).await {
        return failed("open", error);
    }
    let retired = match settle(&state, &request, true, ANSWERED_BY_PIN).await {
        Ok(retired) => retired,
        Err(refusal) => return refusal,
    };
    // The member too: their conversations can be read here now, and nobody asked them.
    let (to_member, to_main) = if main == request.profile_id {
        let notice = linked_with_pin_notice(&request, None, None);
        (tell(&state, &main, notice).await, "same_person")
    } else {
        let keeper = name_in(&members, &main).unwrap_or_else(|| "the main member".to_string());
        let to_member = linked_with_pin_notice(&request, None, Some(&keeper));
        let whose = name_in(&members, &request.profile_id);
        let to_main = linked_with_pin_notice(&request, whose.as_deref(), None);
        (
            tell(&state, &request.profile_id, to_member).await,
            tell(&state, &main, to_main).await,
        )
    };
    tracing::warn!(
        target: "giap::trace",
        kind = "device_linked_with_pin",
        request = %request.id,
        device = %request.device_id,
        member = %request.profile_id,
        to_member,
        to_main,
        "a dashboard was linked with the recovery PIN"
    );
    Json(json!({ "id": request.id, "approved": true, "retired": retired })).into_response()
}

/// The calling device's member, and the main member, as `may_answer` takes them.
async fn answerer(
    state: &AppState,
    principal: Option<&Extension<Principal>>,
) -> Result<(String, Option<String>, Option<String>), Response> {
    let device_id = caller_device(principal)?;
    let caller = attribution(state)
        .device_profile(&device_id)
        .await
        .map_err(|error| failed("caller", error))?;
    let main = main_member(state).await?;
    Ok((device_id, caller, main))
}

/// `GET /device-links`: the open requests the caller may answer.
pub async fn requests(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let (_, caller, main) = match answerer(&state, principal.as_ref()).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    match links(&state).open_requests(Utc::now()).await {
        Ok(open) => {
            let mine: Vec<_> = open
                .into_iter()
                .filter(|r| may_answer(&r.profile_id, caller.as_deref(), main.as_deref()))
                .collect();
            Json(json!({ "requests": mine })).into_response()
        }
        Err(error) => failed("requests", error),
    }
}

fn parsed_time(text: Option<&str>) -> Option<DateTime<Utc>> {
    text.and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc))
}

/// Retire the member's other dashboards unseen for a week: their sessions end and their rows go.
async fn retire_stale_dashboards(state: &AppState, linked: &str, member: &str) -> Vec<String> {
    let devices = match state.device_registry.list_devices().await {
        Ok(devices) => devices,
        Err(error) => {
            tracing::warn!(%error, "could not list devices; no old dashboard was retired");
            return Vec::new();
        }
    };
    let owners = attribution(state);
    let mut rows = Vec::new();
    for device in devices
        .iter()
        .filter(|d| d.device_type == DESKTOP_DEVICE_TYPE)
    {
        let profile_id = owners.device_profile(&device.id).await.ok().flatten();
        rows.push(DashboardRow {
            id: device.id.clone(),
            profile_id,
            last_seen: parsed_time(device.last_seen.as_deref()),
        });
    }
    let mut retired = Vec::new();
    for id in dashboards_to_retire(&rows, linked, member, Utc::now()) {
        let revoked = state.handshake.revoke_device(&id).await;
        let removed = state.device_registry.unregister(&id).await;
        match (&revoked, &removed) {
            (Ok(sessions), Ok(())) => {
                tracing::info!(
                    target: "giap::trace",
                    kind = "dashboard_retired",
                    device = %id,
                    member,
                    sessions = *sessions,
                    replaced_by = linked,
                    "a member's dashboard unseen for a week was retired"
                );
                retired.push(id);
            }
            _ => tracing::warn!(
                device = %id,
                revoked = ?revoked.as_ref().err(),
                removed = ?removed.as_ref().err(),
                "an old dashboard could not be retired"
            ),
        }
    }
    retired
}

/// Record the answer to an open request and, for a yes, make the dashboard the member's and retire
/// their stale ones: all a yes does, whether a phone or the recovery PIN gave it. The retired ids.
/// A dashboard that became somebody's while this answer was on its way stays theirs.
async fn settle(
    state: &AppState,
    request: &DeviceLinkRequest,
    approve: bool,
    answered_from: &str,
) -> Result<Vec<String>, Response> {
    match links(state)
        .close(&request.id, approve, answered_from, Utc::now())
        .await
    {
        Ok(LinkAnswer::Recorded) => {}
        Ok(LinkAnswer::NotOpen) => {
            return Err(turned_away(
                &request.device_id,
                StatusCode::NOT_FOUND,
                "no_such_request",
            ))
        }
        Ok(LinkAnswer::AlreadyLinked) => {
            return Err(turned_away(
                &request.device_id,
                StatusCode::CONFLICT,
                "already_linked",
            ))
        }
        Err(error) => return Err(failed("close", error)),
    }
    let retired = if approve {
        retire_stale_dashboards(state, &request.device_id, &request.profile_id).await
    } else {
        Vec::new()
    };
    tracing::info!(
        target: "giap::trace",
        kind = "device_link_answered",
        request = %request.id,
        device = %request.device_id,
        member = %request.profile_id,
        approved = approve,
        answered_from,
        retired = retired.len(),
        "a dashboard's link request was answered"
    );
    Ok(retired)
}

async fn answer(
    state: Arc<AppState>,
    principal: Option<Extension<Principal>>,
    id: String,
    approve: bool,
) -> Response {
    let (device_id, caller, main) = match answerer(&state, principal.as_ref()).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let request = match links(&state).open_request(&id, Utc::now()).await {
        Ok(Some(request)) => request,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "no_such_request"),
        Err(error) => return failed("request", error),
    };
    if !may_answer(&request.profile_id, caller.as_deref(), main.as_deref()) {
        return turned_away(&device_id, StatusCode::FORBIDDEN, "not_yours_to_answer");
    }
    match settle(&state, &request, approve, &device_id).await {
        Ok(retired) => {
            Json(json!({ "id": id, "approved": approve, "retired": retired })).into_response()
        }
        Err(refusal) => refusal,
    }
}

/// `POST /device-links/{id}/approve`
pub async fn approve(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
) -> Response {
    answer(state, principal, id, true).await
}

/// `POST /device-links/{id}/decline`
pub async fn decline(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
) -> Response {
    answer(state, principal, id, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use pond_core::mcp::domain::notice_delivery::passes_quiet_hours;

    fn request() -> DeviceLinkRequest {
        DeviceLinkRequest::new(
            "r1".into(),
            "pond-desktop-df03baaa".into(),
            "Pond dashboard".into(),
            "halima".into(),
            Utc::now(),
        )
    }

    #[test]
    fn link_notices_go_out_in_quiet_hours() {
        for notice in [
            link_notice(&request(), None),
            link_notice(&request(), Some("Halima")),
            linked_with_pin_notice(&request(), None, Some("Jerry")),
            linked_with_pin_notice(&request(), Some("Halima"), None),
        ] {
            assert!(
                passes_quiet_hours(&notice),
                "asked for or done just now, it must not wait for the morning: {}",
                notice.title
            );
        }
        assert_eq!(
            link_notice(&request(), None).category,
            "action_required",
            "it waits for an answer"
        );
    }

    #[test]
    fn the_main_member_reads_whose_the_dashboard_would_become() {
        let theirs = link_notice(&request(), None);
        let main = link_notice(&request(), Some("Halima"));
        assert_eq!(theirs.title, "A dashboard asks to be yours");
        assert_eq!(main.title, "A dashboard asks to be Halima's");
        assert!(
            main.body.contains("Halima's conversations"),
            "{}",
            main.body
        );
        assert_ne!(
            theirs.id, main.id,
            "one id would leave one of them out of the notice history"
        );
    }

    #[test]
    fn a_pin_link_tells_each_reader_whose_it_is_and_who_changes_the_pin() {
        let own = linked_with_pin_notice(&request(), None, None);
        assert!(own.body.contains("your conversations"), "{}", own.body);
        assert!(own.body.ends_with("and change the PIN."), "{}", own.body);
        let member = linked_with_pin_notice(&request(), None, Some("Jerry"));
        assert!(
            member.body.contains("your conversations"),
            "{}",
            member.body
        );
        assert!(
            member.body.ends_with("and ask Jerry to change the PIN."),
            "{}",
            member.body
        );
        let main = linked_with_pin_notice(&request(), Some("Halima"), None);
        assert!(
            main.body.contains("Halima's conversations"),
            "{}",
            main.body
        );
        assert_ne!(
            member.id, main.id,
            "one id would leave one of them out of the notice history"
        );
    }
}
