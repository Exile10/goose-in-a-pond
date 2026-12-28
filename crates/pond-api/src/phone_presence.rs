//! Knowing a member is home from their own phone (`pond_core::user_data::domain::phone_presence`).
//!
//! `GET /presence/phone` tells the calling phone whether it is linked and whether it counts as
//! home; `POST /presence/phone {device_name}` links it to the paired Bluetooth device of that name;
//! `DELETE /presence/phone` unlinks it. Only the phone itself can do either: the caller is the
//! device its token was issued to, and the member is the one that device belongs to. A guest may
//! only unlink: a phone is linked by a name its caller sends, so a guest who sent a member's could
//! watch that member come and go.
//!
//! [`spawn`] asks every linked phone but a guest's for its name each minute (`hcitool name`, a
//! remote name request: no connection, no audio taken) and publishes `BusEvent::Presence` on each
//! edge, with `IdentificationSource::PairedDevice`, since the evidence is a device paired to that
//! member.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use chrono::Utc;
use pond_core::security::ports::policy::Principal;
use pond_core::shared::domain::session_activity::{PresenceTransition, ProfilePresence};
use pond_core::shared::ports::event_bus::{BusEvent, EventBus};
use pond_core::user_data::domain::phone_presence::{
    match_bluetooth_name, PhoneLink, PresenceTracker, PROBE_EVERY_SECS,
};
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::domain::session::IdentificationSource;
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::phone_presence::PhoneLinks;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use pond_infra::sqlite_phone_presence::SqlitePhoneLinks;
use serde::Deserialize;
use serde_json::json;
use sqlx::{Pool, Sqlite};

use crate::AppState;

/// One remote name request; a phone out of range answers nothing, and the page times out sooner.
const NAME_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What the pond believes about each linked phone, shared by the probe loop and the status route.
static TRACKER: LazyLock<Mutex<PresenceTracker>> =
    LazyLock::new(|| Mutex::new(PresenceTracker::new()));

/// Held from reading whose an address is to storing its link, so two phones cannot both take it.
static LINKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn tracker() -> std::sync::MutexGuard<'static, PresenceTracker> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner())
}

fn refuse(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

fn failed(what: &'static str, error: anyhow::Error) -> Response {
    tracing::warn!(kind = "phone_presence_failed", %error, what, "a phone presence request failed");
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "phone_presence_unavailable",
    )
}

fn links(pool: &Pool<Sqlite>) -> SqlitePhoneLinks {
    SqlitePhoneLinks::new(pool.clone())
}

/// The calling phone and the member it belongs to. A caller with no token, or a device that is
/// nobody's, cannot say whose presence this would be.
async fn caller(
    state: &AppState,
    principal: Option<&Extension<Principal>>,
) -> Result<(String, String), Response> {
    let device_id = principal
        .and_then(|Extension(p)| p.device_id.clone())
        .ok_or_else(|| refuse(StatusCode::FORBIDDEN, "not_a_paired_device"))?;
    let attribution = SqliteDeviceAttribution::new(state.db.system.clone());
    match attribution.device_profile(&device_id).await {
        Ok(Some(profile_id)) => Ok((device_id, profile_id)),
        Ok(None) => Err(refuse(StatusCode::CONFLICT, "device_has_no_member")),
        Err(error) => Err(failed("device_profile", error)),
    }
}

/// [`caller`], unless its member is a guest. A role that cannot be read is neither answer.
async fn member_caller(
    state: &AppState,
    principal: Option<&Extension<Principal>>,
) -> Result<(String, String), Response> {
    let (device_id, profile_id) = caller(state, principal).await?;
    let role = match state.profile_repo.get(&profile_id).await {
        Ok(Some(profile)) => {
            crate::pairing_lock::seated_role(state, &profile_id, profile.role).await
        }
        Ok(None) => Role::Guest,
        Err(error) => {
            tracing::warn!(kind = "phone_presence_failed", %error, device_id, "could not read the role of a phone's member");
            return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "role_unavailable"));
        }
    };
    if role == Role::Guest {
        tracing::warn!(
            kind = "phone_presence_refused",
            device_id,
            profile_id,
            "a guest's phone asked to be linked, or whether it is home"
        );
        return Err(refuse(StatusCode::FORBIDDEN, "presence_members_only"));
    }
    Ok((device_id, profile_id))
}

fn status_body(link: Option<&PhoneLink>) -> serde_json::Value {
    match link {
        None => json!({ "linked": false }),
        Some(link) => {
            let (home, last_seen) = tracker().status(&link.device_id);
            json!({
                "linked": true,
                "bluetooth_name": link.bluetooth_name,
                "bluetooth_address": link.bluetooth_address,
                "home": home,
                "last_seen": last_seen,
                "linked_at": link.linked_at,
            })
        }
    }
}

/// `GET /presence/phone`: whether this phone is linked, and whether it counts as home now.
pub async fn phone_status(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let (device_id, _) = match member_caller(&state, principal.as_ref()).await {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    match links(&state.db.system).link_for(&device_id).await {
        Ok(link) => Json(status_body(link.as_ref())).into_response(),
        Err(error) => failed("link_for", error),
    }
}

#[derive(Deserialize)]
pub struct LinkBody {
    /// The phone's own name, which its Bluetooth name usually is.
    device_name: String,
}

/// `(address, name)` from a `bluetoothctl paired-devices` or `devices Paired` answer.
pub fn parse_paired_named(list: &str) -> Vec<(String, String)> {
    list.lines()
        .filter_map(|line| line.strip_prefix("Device "))
        .filter_map(|rest| {
            let (address, name) = rest.split_once(' ')?;
            Some((
                crate::connections::valid_mac(address)?,
                name.trim().to_string(),
            ))
        })
        .collect()
}

/// Stores `link`, unless its address is already another member's phone. A link this member made
/// before their phone was paired again, or one a guest left, gives the address up.
async fn store_link(pool: &Pool<Sqlite>, link: &PhoneLink) -> Result<(), Response> {
    let _one_at_a_time = LINKING.lock().await;
    let store = links(pool);
    let linked = store.links().await.map_err(|e| failed("links", e))?;
    let guests = store
        .guests_devices()
        .await
        .map_err(|e| failed("guests_devices", e))?;
    let attribution = SqliteDeviceAttribution::new(pool.clone());
    let mut replaced = Vec::new();
    for other in linked {
        if other.device_id == link.device_id || other.bluetooth_address != link.bluetooth_address {
            continue;
        }
        let holder = attribution
            .device_profile(&other.device_id)
            .await
            .map_err(|e| failed("device_profile", e))?
            .unwrap_or(other.profile_id);
        if holder != link.profile_id && !guests.contains(&other.device_id) {
            tracing::warn!(
                kind = "phone_presence_address_taken",
                device_id = %link.device_id,
                linked_device_id = %other.device_id,
                "a phone asked to be linked by a name that is already another member's phone"
            );
            return Err(refuse(StatusCode::CONFLICT, "phone_linked_to_another"));
        }
        replaced.push(other.device_id);
    }
    store.link(link).await.map_err(|e| failed("link", e))?;
    tracker().forget(&link.device_id);
    for old in replaced {
        store.unlink(&old).await.map_err(|e| failed("unlink", e))?;
        tracker().forget(&old);
        tracing::info!(
            kind = "phone_presence_replaced",
            device_id = %link.device_id,
            old_device_id = %old,
            "a phone took its address over from an older link"
        );
    }
    Ok(())
}

/// `POST /presence/phone`: link this phone to the paired Bluetooth device with its name.
pub async fn link_phone(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<LinkBody>,
) -> Response {
    let (device_id, profile_id) = match member_caller(&state, principal.as_ref()).await {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    let Some(list) = crate::bluetooth_keeper::paired_devices().await else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "bluetooth_unavailable");
    };
    let paired = parse_paired_named(&list);
    let address = match match_bluetooth_name(&body.device_name, &paired) {
        Ok(address) => address,
        Err(refusal) => {
            tracing::info!(
                kind = "phone_presence_unmatched",
                device_id,
                device_name = %body.device_name,
                paired = paired.len(),
                code = refusal.code(),
                "a phone asked to be linked, and no single paired device has its name"
            );
            return refuse(StatusCode::CONFLICT, refusal.code());
        }
    };
    let link = PhoneLink {
        device_id: device_id.clone(),
        profile_id,
        bluetooth_address: address,
        bluetooth_name: body.device_name.trim().to_string(),
        linked_at: Utc::now(),
    };
    if let Err(refusal) = store_link(&state.db.system, &link).await {
        return refusal;
    }
    tracing::info!(
        kind = "phone_presence_linked",
        device_id,
        profile_id = %link.profile_id,
        address = %link.bluetooth_address,
        "a member's phone is linked; the pond will know when they are home"
    );
    Json(status_body(Some(&link))).into_response()
}

/// `DELETE /presence/phone`: stop using this phone to know its member is home.
pub async fn unlink_phone(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let (device_id, profile_id) = match caller(&state, principal.as_ref()).await {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    match links(&state.db.system).unlink(&device_id).await {
        Ok(was_linked) => {
            tracker().forget(&device_id);
            tracing::info!(
                kind = "phone_presence_unlinked",
                device_id,
                profile_id,
                was_linked,
                "a member's phone is no longer used for presence"
            );
            Json(json!({ "linked": false })).into_response()
        }
        Err(error) => failed("unlink", error),
    }
}

/// Whether the phone at `address` answered a remote name request. Never connects.
async fn answers(address: &str) -> bool {
    let request = tokio::process::Command::new("hcitool")
        .args(["name", address])
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(NAME_REQUEST_TIMEOUT, request).await {
        Ok(Ok(out)) => {
            out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
        }
        Ok(Err(error)) => {
            tracing::debug!(%error, "hcitool could not run");
            false
        }
        Err(_) => false,
    }
}

/// Tells the pond that the member `link` was made for came home, or left.
fn announce(bus: &dyn EventBus, link: &PhoneLink, transition: PresenceTransition) {
    bus.publish(BusEvent::Presence(ProfilePresence {
        profile_id: link.profile_id.clone(),
        transition,
        source: IdentificationSource::PairedDevice,
        confidence: None,
        session_id: format!("phone:{}", link.device_id),
        at: Utc::now(),
    }));
}

/// Stops believing anything of `link`'s phone, and announces it gone if it was home: whoever follows
/// arrivals would otherwise hold its member home for good. Announced with the tracker held, as
/// [`hear`] does, so an arrival cannot be told after the departure that ends it.
fn forget(bus: Option<&dyn EventBus>, link: &PhoneLink) {
    let mut tracker = tracker();
    let (was_home, _) = tracker.status(&link.device_id);
    tracker.forget(&link.device_id);
    if let (true, Some(bus)) = (was_home, bus) {
        announce(bus, link, PresenceTransition::Departed);
    }
}

/// Takes in whether `link`'s phone answered, and tells the pond if its member came home or left.
/// Nothing comes of a phone forgotten while it was being asked.
fn hear(bus: &dyn EventBus, link: &PhoneLink, answered: bool) {
    let mut tracker = tracker();
    let edge = tracker.observe(&link.device_id, answered, Utc::now());
    tracing::debug!(device_id = %link.device_id, answered, "asked a linked phone");
    let Some(transition) = edge else { return };
    tracing::info!(
        kind = "phone_presence_edge",
        profile_id = %link.profile_id,
        device_id = %link.device_id,
        transition = transition.as_str(),
        "a member's phone says they {}",
        if answered { "came home" } else { "left" }
    );
    announce(bus, link, transition);
}

/// `member`'s linked phones, read before they are removed since the links go with them. Links that
/// cannot be read are logged and answered as none: presence is no reason to keep a member.
pub(crate) async fn links_of(pool: &Pool<Sqlite>, member: &str) -> Vec<PhoneLink> {
    match links(pool).links().await {
        Ok(all) => all
            .into_iter()
            .filter(|link| link.profile_id == member)
            .collect(),
        Err(error) => {
            tracing::warn!(kind = "phone_presence_failed", %error, profile_id = member, "could not read the linked phones of a member being removed");
            Vec::new()
        }
    }
}

/// Forgets the phones of a member who was removed.
pub(crate) fn forget_removed(bus: Option<&dyn EventBus>, links: &[PhoneLink]) {
    for link in links {
        forget(bus, link);
        tracing::info!(
            kind = "phone_presence_unlinked",
            device_id = %link.device_id,
            profile_id = %link.profile_id,
            "a removed member's phone is no longer used for presence"
        );
    }
}

/// The links to ask this round, a guest's left out and what was believed of it forgotten. One that
/// was home is announced as gone, or whoever follows arrivals would hold them home for good. `held`
/// is the guests' phones of the last round, so each change is logged once.
async fn links_to_ask(
    store: &SqlitePhoneLinks,
    bus: &dyn EventBus,
    held: &mut HashSet<String>,
) -> anyhow::Result<Vec<PhoneLink>> {
    let guests = store.guests_devices().await?;
    let (guests_links, linked): (Vec<_>, Vec<_>) = store
        .links()
        .await?
        .into_iter()
        .partition(|link| guests.contains(&link.device_id));
    for link in &guests_links {
        forget(Some(bus), link);
    }
    for device_id in guests.difference(held) {
        tracing::info!(
            kind = "phone_presence_held",
            device_id,
            "a linked phone is a guest's; the pond no longer asks whether it is home"
        );
    }
    for device_id in held.difference(&guests) {
        tracing::info!(
            kind = "phone_presence_released",
            device_id,
            "a linked phone is no longer a guest's, or no longer linked"
        );
    }
    *held = guests;
    Ok(linked)
}

/// Starts the probe loop. Stops, with a warning, where `hcitool` is missing.
pub fn spawn(pool: Pool<Sqlite>, bus: Arc<dyn EventBus>) {
    tokio::spawn(async move {
        if tokio::process::Command::new("hcitool")
            .arg("dev")
            .output()
            .await
            .is_err()
        {
            tracing::warn!(
                kind = "phone_presence_unavailable",
                "hcitool is not installed; the pond cannot tell from members' phones who is home"
            );
            return;
        }
        tracing::info!(
            kind = "phone_presence_started",
            every_secs = PROBE_EVERY_SECS,
            "asking members' linked phones whether they are home"
        );
        let store = links(&pool);
        let mut interval = tokio::time::interval(Duration::from_secs(PROBE_EVERY_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut held = HashSet::new();
        loop {
            interval.tick().await;
            tracker().begin_round();
            let linked = match links_to_ask(&store, bus.as_ref(), &mut held).await {
                Ok(linked) => linked,
                Err(error) => {
                    tracing::warn!(kind = "phone_presence_failed", %error, "could not read the linked phones");
                    continue;
                }
            };
            for link in linked {
                let answered = answers(&link.bluetooth_address).await;
                hear(bus.as_ref(), &link, answered);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{FutureExt, StreamExt};
    use pond_core::shared::services::in_process_event_bus::InProcessEventBus;

    #[test]
    fn the_paired_list_yields_addresses_with_their_names() {
        let list =
            "Device AA:BB:CC:00:04:EC Brian's A57\nDevice AA:BB:CC:00:02:30 Beat Pro\nnoise\n";
        assert_eq!(
            parse_paired_named(list),
            [
                ("AA:BB:CC:00:04:EC".to_string(), "Brian's A57".to_string()),
                ("AA:BB:CC:00:02:30".to_string(), "Beat Pro".to_string()),
            ]
        );
    }

    #[test]
    fn a_status_without_a_link_says_so_and_nothing_else() {
        assert_eq!(status_body(None), json!({ "linked": false }));
    }

    const ADDRESS: &str = "AA:BB:CC:00:04:EC";

    /// Jerry and Liz, members, and Ada, a guest. The tracker is shared by every test here, so each
    /// names phones of its own.
    async fn home() -> crate::test_support::TestState {
        let pond = crate::test_support::app_state().await;
        for (who, role) in [("jerry", "member"), ("liz", "member"), ("ada", "guest")] {
            sqlx::query(
                "INSERT INTO profiles (id, display_name, avatar_emoji, role) VALUES (?, ?, '', ?)",
            )
            .bind(who)
            .bind(who)
            .bind(role)
            .execute(&pond.state.db.system)
            .await
            .unwrap();
        }
        pond
    }

    /// A phone of `member`'s, and the link it would ask for.
    async fn phone(pool: &Pool<Sqlite>, id: &str, member: &str, address: &str) -> PhoneLink {
        sqlx::query(
            "INSERT INTO devices (id, name, device_type, profile_id) VALUES (?, ?, 'gotg', ?)",
        )
        .bind(id)
        .bind(id)
        .bind(member)
        .execute(pool)
        .await
        .unwrap();
        PhoneLink {
            device_id: id.into(),
            profile_id: member.into(),
            bluetooth_address: address.into(),
            bluetooth_name: "Brian's A57".into(),
            linked_at: Utc::now(),
        }
    }

    async fn linked(pool: &Pool<Sqlite>) -> Vec<String> {
        let all = links(pool).links().await.unwrap();
        all.into_iter().map(|link| link.device_id).collect()
    }

    #[tokio::test]
    async fn another_members_phone_is_refused_and_ones_own_links_again() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        let jerrys = phone(pool, "taken-jerry", "jerry", ADDRESS).await;
        let lizs = phone(pool, "taken-liz", "liz", ADDRESS).await;
        store_link(pool, &jerrys).await.unwrap();

        let refusal = store_link(pool, &lizs).await.unwrap_err();
        assert_eq!(refusal.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(refusal.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "error": "phone_linked_to_another" }));
        assert_eq!(linked(pool).await, ["taken-jerry"]);

        store_link(pool, &jerrys).await.unwrap();
        assert_eq!(linked(pool).await, ["taken-jerry"]);

        let own = phone(pool, "taken-liz-own", "liz", "AA:BB:CC:00:04:ED").await;
        store_link(pool, &own).await.unwrap();
        assert_eq!(linked(pool).await, ["taken-jerry", "taken-liz-own"]);
    }

    #[tokio::test]
    async fn a_phone_paired_again_takes_its_own_link_over() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        let old = phone(pool, "again-old", "jerry", ADDRESS).await;
        let new = phone(pool, "again-new", "jerry", ADDRESS).await;
        store_link(pool, &old).await.unwrap();
        tracker().observe("again-old", true, Utc::now());

        store_link(pool, &new).await.unwrap();
        assert_eq!(linked(pool).await, ["again-new"]);
        assert_eq!(tracker().status("again-old"), (false, None));

        // The old row may belong to nobody by the time the phone is paired again.
        let newest = phone(pool, "again-newest", "jerry", ADDRESS).await;
        SqliteDeviceAttribution::new(pool.clone())
            .set_device_profile("again-new", None)
            .await
            .unwrap();
        store_link(pool, &newest).await.unwrap();
        assert_eq!(linked(pool).await, ["again-newest"]);
    }

    /// Or a guest who took a member's address before they were refused would keep it from them.
    #[tokio::test]
    async fn a_guests_old_link_gives_the_address_up() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        let adas = phone(pool, "gives-ada", "ada", ADDRESS).await;
        links(pool).link(&adas).await.unwrap();

        let jerrys = phone(pool, "gives-jerry", "jerry", ADDRESS).await;
        store_link(pool, &jerrys).await.unwrap();
        assert_eq!(linked(pool).await, ["gives-jerry"]);
    }

    #[tokio::test]
    async fn a_removed_members_phone_departs_once_and_only_if_it_was_home() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        for (id, member, address) in [
            ("gone-home", "ada", ADDRESS),
            ("gone-away", "ada", "AA:BB:CC:00:04:ED"),
            ("gone-other", "jerry", "AA:BB:CC:00:04:EE"),
        ] {
            let link = phone(pool, id, member, address).await;
            links(pool).link(&link).await.unwrap();
        }
        tracker().observe("gone-home", true, Utc::now());
        tracker().observe("gone-other", true, Utc::now());

        let theirs = links_of(pool, "ada").await;
        assert_eq!(theirs.len(), 2);
        pond.state.profile_repo.delete("ada").await.unwrap();
        assert_eq!(linked(pool).await, ["gone-other"]);

        let bus = InProcessEventBus::new();
        let mut heard = bus.subscribe();
        forget_removed(Some(&bus), &theirs);
        forget_removed(Some(&bus), &theirs);
        let Some(Some(BusEvent::Presence(left))) = heard.next().now_or_never() else {
            panic!("the departure was not announced");
        };
        assert_eq!(
            (left.session_id.as_str(), left.transition),
            ("phone:gone-home", PresenceTransition::Departed)
        );
        assert!(heard.next().now_or_never().is_none(), "told once");
        assert!(tracker().status("gone-other").0);
    }

    /// The probe loop read Grace's link, and she was removed while her phone was being asked.
    #[tokio::test]
    async fn an_answer_after_the_removal_does_not_bring_the_member_home() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        sqlx::query(
            "INSERT INTO profiles (id, display_name, avatar_emoji, role) \
             VALUES ('grace', 'Grace', '', 'member')",
        )
        .execute(pool)
        .await
        .unwrap();
        let link = phone(pool, "asked-grace", "grace", ADDRESS).await;
        links(pool).link(&link).await.unwrap();
        let bus = InProcessEventBus::new();
        let mut heard = bus.subscribe();
        hear(&bus, &link, true);

        let asked = links_to_ask(&links(pool), &bus, &mut HashSet::new())
            .await
            .unwrap();
        let theirs = links_of(pool, "grace").await;
        pond.state.profile_repo.delete("grace").await.unwrap();
        forget_removed(Some(&bus), &theirs);
        for link in &asked {
            hear(&bus, link, true);
        }

        let mut told = Vec::new();
        while let Some(Some(BusEvent::Presence(edge))) = heard.next().now_or_never() {
            told.push((edge.profile_id, edge.transition));
        }
        assert_eq!(asked.len(), 1);
        assert_eq!(
            told,
            [
                ("grace".to_string(), PresenceTransition::Arrived),
                ("grace".to_string(), PresenceTransition::Departed),
            ]
        );
        assert_eq!(tracker().status("asked-grace"), (false, None));
    }

    #[tokio::test]
    async fn a_guests_link_is_not_asked_until_they_are_a_member_again() {
        let pond = home().await;
        let pool = &pond.state.db.system;
        let store = links(pool);
        for (id, member, address) in [
            ("asked-jerry", "jerry", ADDRESS),
            ("asked-liz", "liz", "AA:BB:CC:00:04:ED"),
        ] {
            let link = phone(pool, id, member, address).await;
            store.link(&link).await.unwrap();
            tracker().observe(id, true, Utc::now());
        }
        let bus = InProcessEventBus::new();
        let mut heard = bus.subscribe();
        let mut held = HashSet::new();
        assert_eq!(
            links_to_ask(&store, &bus, &mut held).await.unwrap().len(),
            2
        );
        assert!(held.is_empty());

        let profiles = &pond.state.profile_repo;
        profiles.set_role("liz", Role::Guest, None).await.unwrap();
        let asked = links_to_ask(&store, &bus, &mut held).await.unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].device_id, "asked-jerry");
        assert_eq!(held, HashSet::from(["asked-liz".to_string()]));
        assert_eq!(tracker().status("asked-liz"), (false, None));
        assert!(tracker().status("asked-jerry").0);
        // Whoever follows arrivals had Liz home, and nobody will see her phone leave now.
        let Some(Some(BusEvent::Presence(left))) = heard.next().now_or_never() else {
            panic!("the guest's departure was not announced");
        };
        assert_eq!(
            (left.profile_id.as_str(), left.transition),
            ("liz", PresenceTransition::Departed)
        );
        links_to_ask(&store, &bus, &mut held).await.unwrap();
        assert!(
            heard.next().now_or_never().is_none(),
            "a departure is told once"
        );

        profiles.set_role("liz", Role::Member, None).await.unwrap();
        assert_eq!(
            links_to_ask(&store, &bus, &mut held).await.unwrap().len(),
            2
        );
        assert!(held.is_empty());
    }
}
