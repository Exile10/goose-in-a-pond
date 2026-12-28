//! Removing a member signs out and removes the phones and dashboards linked to them, in the same
//! step. Every device here pairs for real, so its tokens are ones the pond issued.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hmac::Mac;
use pond_core::security::ports::handshake::{
    Handshake, HandshakeResponse, InitRequest, RefreshRequest, VerifyRequest,
};
use pond_core::user_data::domain::phone_presence::PhoneLink;
use pond_core::user_data::domain::profile::CreateProfileRequest;
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::device_registry::{DeviceRegistry, RegisterDeviceRequest};
use pond_core::user_data::ports::phone_presence::PhoneLinks;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_infra::db::Database;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use pond_infra::sqlite_device_registry::SqliteDeviceRegistry;
use pond_infra::sqlite_handshake::SqliteHandshakeAdapter;
use pond_infra::sqlite_phone_presence::SqlitePhoneLinks;
use pond_infra::sqlite_profile::SqliteProfileRepository;
use sqlx::SqlitePool;

struct Home {
    handshake: SqliteHandshakeAdapter,
    profiles: SqliteProfileRepository,
    devices: SqliteDeviceRegistry,
    attribution: SqliteDeviceAttribution,
    pool: SqlitePool,
    jerry: String,
    grace: String,
    _dir: tempfile::TempDir,
}

/// Jerry, the owner, and Grace, a member.
async fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let pool = Database::init(dir.path()).await.unwrap().system;
    let profiles = SqliteProfileRepository::new(pool.clone());
    let jerry = member(&profiles, "Jerry").await;
    let grace = member(&profiles, "Grace").await;
    Home {
        handshake: SqliteHandshakeAdapter::new(pool.clone(), None),
        profiles,
        devices: SqliteDeviceRegistry::new(pool.clone()),
        attribution: SqliteDeviceAttribution::new(pool.clone()),
        pool,
        jerry,
        grace,
        _dir: dir,
    }
}

async fn member(profiles: &SqliteProfileRepository, name: &str) -> String {
    profiles
        .create(CreateProfileRequest {
            display_name: name.into(),
            avatar_emoji: "duck".into(),
        })
        .await
        .unwrap()
        .id
}

/// `device` answering a challenge with `code`, as the dashboard does.
async fn answer(home: &Home, code: &str, device: &str, client_type: &str) -> HandshakeResponse {
    try_answer(home, code, device, client_type).await.unwrap()
}

/// [`answer`], for a pond that may fail at it.
async fn try_answer(
    home: &Home,
    code: &str,
    device: &str,
    client_type: &str,
) -> anyhow::Result<HandshakeResponse> {
    let init = home
        .handshake
        .init_handshake(InitRequest {
            client_id: device.into(),
            client_type: client_type.into(),
            client_version: "test".into(),
        })
        .await
        .unwrap();
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(code.as_bytes()).unwrap();
    mac.update(&B64.decode(init.challenge).unwrap());
    mac.update(device.as_bytes());
    let mac = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    home.handshake
        .verify_handshake(VerifyRequest {
            challenge_id: init.challenge_id,
            mac,
            device_name: Some(format!("{device}'s name")),
        })
        .await
}

/// `(session token, refresh token)` of a device paired with a code made for `member`.
async fn paired(
    home: &Home,
    device: &str,
    client_type: &str,
    member: Option<&str>,
) -> (String, String) {
    let code = home.handshake.issue_pairing_code_for(member).await.unwrap();
    let paired = answer(home, &code.code, device, client_type).await;
    assert!(paired.accepted, "{:?}", paired.rejection_reason);
    (paired.session_token.unwrap(), paired.refresh_token.unwrap())
}

async fn refreshed(home: &Home, refresh_token: String) -> HandshakeResponse {
    home.handshake
        .refresh(RefreshRequest { refresh_token })
        .await
        .unwrap()
}

async fn count(home: &Home, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(&home.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn removing_a_member_signs_out_their_devices_and_nobody_elses() {
    let home = home().await;
    let phone = paired(&home, "phone-grace", "gotg", Some(&home.grace)).await;
    let dashboard = paired(&home, "desk-grace", "desktop", Some(&home.grace)).await;
    let jerrys = paired(&home, "phone-jerry", "gotg", Some(&home.jerry)).await;
    let tablet = paired(&home, "tablet", "gotg", None).await;
    for device in ["phone-grace", "phone-jerry"] {
        sqlx::query("INSERT INTO push_tokens (device_id, token, platform) VALUES (?, ?, 'fcm')")
            .bind(device)
            .bind(format!("push-{device}"))
            .execute(&home.pool)
            .await
            .unwrap();
    }
    SqlitePhoneLinks::new(home.pool.clone())
        .link(&PhoneLink {
            device_id: "phone-grace".into(),
            profile_id: home.grace.clone(),
            bluetooth_address: "00:00:5E:00:53:01".into(),
            bluetooth_name: "Grace's phone".into(),
            linked_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    assert_eq!(home.attribution.unlinked_clients().await.unwrap(), 1);

    let mut signed_out: Vec<(String, String)> = home
        .profiles
        .delete(&home.grace)
        .await
        .unwrap()
        .into_iter()
        .map(|device| (device.id, device.name))
        .collect();
    signed_out.sort();
    assert_eq!(
        signed_out,
        [
            ("desk-grace".to_string(), "desk-grace's name".to_string()),
            ("phone-grace".to_string(), "phone-grace's name".to_string()),
        ]
    );

    for (session, refresh) in [phone, dashboard] {
        assert!(!home.handshake.validate_token(&session).await.unwrap());
        assert!(!refreshed(&home, refresh).await.accepted);
    }
    for device in ["phone-grace", "desk-grace"] {
        assert!(home.devices.get_device(device).await.unwrap().is_none());
        assert!(!home.handshake.device_signed_in(device).await.unwrap());
    }
    assert_eq!(count(&home, "push_tokens").await, 1, "Jerry's stays");
    assert_eq!(count(&home, "phone_presence_links").await, 0);

    for (session, _) in [jerrys, tablet] {
        assert!(home.handshake.validate_token(&session).await.unwrap());
    }
    assert_eq!(
        home.attribution.unlinked_clients().await.unwrap(),
        1,
        "the tablet, and no phone of Grace's"
    );
}

/// Whichever of the two takes the database first, no session of the removed member's is left.
#[tokio::test]
async fn a_refresh_racing_the_removal_leaves_no_session() {
    let home = home().await;
    for round in 0..10 {
        let ada = member(&home.profiles, "Ada").await;
        let device = format!("phone-ada-{round}");
        let (_, refresh_token) = paired(&home, &device, "gotg", Some(&ada)).await;

        let (rotated, removed) = tokio::join!(
            home.handshake.refresh(RefreshRequest { refresh_token }),
            home.profiles.delete(&ada),
        );
        assert_eq!(removed.unwrap().len(), 1);
        if let Some(session) = rotated.unwrap().session_token {
            assert!(
                !home.handshake.validate_token(&session).await.unwrap(),
                "round {round}: the refresh outlived the removal"
            );
        }
        assert!(!home.handshake.device_signed_in(&device).await.unwrap());
    }
}

/// Whichever comes first, a phone pairing with the removed member's code is left with no session
/// and no device row: never tokens for a phone that nobody can see.
#[tokio::test]
async fn a_pairing_racing_the_removal_leaves_no_session() {
    let home = home().await;
    for round in 0..10 {
        let ada = member(&home.profiles, "Ada").await;
        let device = format!("phone-ada-{round}");
        let code = home
            .handshake
            .issue_pairing_code_for(Some(&ada))
            .await
            .unwrap()
            .code;

        let (paired, removed) = tokio::join!(
            answer(&home, &code, &device, "gotg"),
            home.profiles.delete(&ada),
        );
        removed.unwrap();
        if let Some(session) = paired.session_token {
            assert!(
                !home.handshake.validate_token(&session).await.unwrap(),
                "round {round}: the pairing outlived the removal"
            );
        }
        assert!(!home.handshake.device_signed_in(&device).await.unwrap());
        assert!(home.devices.get_device(&device).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn a_pairing_whose_device_cannot_be_written_issues_nothing_and_keeps_the_code() {
    let home = home().await;
    let code = home
        .handshake
        .issue_pairing_code_for(Some(&home.grace))
        .await
        .unwrap()
        .code;
    sqlx::query(
        "CREATE TRIGGER refuse_device BEFORE INSERT ON devices \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&home.pool)
    .await
    .unwrap();
    assert!(try_answer(&home, &code, "phone-grace", "gotg")
        .await
        .is_err());
    assert_eq!(count(&home, "session_tokens").await, 0);

    sqlx::query("DROP TRIGGER refuse_device")
        .execute(&home.pool)
        .await
        .unwrap();
    assert!(answer(&home, &code, "phone-grace", "gotg").await.accepted);
}

/// A renewal whose answer was lost may be asked for again, but not once its member is gone.
#[tokio::test]
async fn a_lost_renewal_is_not_made_good_after_the_removal() {
    let home = home().await;
    let (_, old) = paired(&home, "phone-grace", "gotg", Some(&home.grace)).await;
    let replaced = refreshed(&home, old.clone()).await.refresh_token.unwrap();
    let newest = refreshed(&home, old.clone()).await.refresh_token.unwrap();

    home.profiles.delete(&home.grace).await.unwrap();
    for token in [old, replaced, newest] {
        assert!(!refreshed(&home, token).await.accepted);
    }
    assert!(!home
        .handshake
        .device_signed_in("phone-grace")
        .await
        .unwrap());
}

#[tokio::test]
async fn a_code_made_for_a_removed_member_pairs_nobody() {
    let home = home().await;
    let code = home
        .handshake
        .issue_pairing_code_for(Some(&home.grace))
        .await
        .unwrap()
        .code;
    home.profiles.delete(&home.grace).await.unwrap();

    assert!(home
        .handshake
        .current_pairing_code()
        .await
        .unwrap()
        .is_none());
    let refused = answer(&home, &code, "phone-grace", "gotg").await;
    assert!(!refused.accepted);
    assert_eq!(refused.session_token, None);
    assert!(home
        .devices
        .get_device("phone-grace")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_code_made_for_another_member_still_pairs() {
    let home = home().await;
    let code = home
        .handshake
        .issue_pairing_code_for(Some(&home.jerry))
        .await
        .unwrap()
        .code;
    home.profiles.delete(&home.grace).await.unwrap();
    assert!(
        answer(&home, &code, "phone-jerry", "gotg").await.accepted,
        "Grace's removal retired Jerry's code"
    );
}

#[tokio::test]
async fn a_lamp_linked_to_a_member_is_only_unlinked() {
    let home = home().await;
    let lamp = home
        .devices
        .register(RegisterDeviceRequest {
            id: Some("lamp-1".into()),
            name: "Reading lamp".into(),
            device_type: "light".into(),
            hostname: None,
            capabilities: vec![],
            room_id: None,
        })
        .await
        .unwrap()
        .id;
    home.attribution
        .set_device_profile(&lamp, Some(&home.grace))
        .await
        .unwrap();

    assert!(home.profiles.delete(&home.grace).await.unwrap().is_empty());
    assert!(home.devices.get_device(&lamp).await.unwrap().is_some());
    assert_eq!(home.attribution.device_profile(&lamp).await.unwrap(), None);
}

#[tokio::test]
async fn a_failed_removal_signs_nobody_out() {
    let home = home().await;
    let (session, _) = paired(&home, "phone-grace", "gotg", Some(&home.grace)).await;
    home.handshake
        .issue_pairing_code_for(Some(&home.grace))
        .await
        .unwrap();
    // The last statement of the removal, so everything before it has to be undone.
    sqlx::query(
        "CREATE TRIGGER refuse_removal BEFORE DELETE ON profiles \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&home.pool)
    .await
    .unwrap();

    assert!(home.profiles.delete(&home.grace).await.is_err());
    assert!(home.profiles.get(&home.grace).await.unwrap().is_some());
    assert!(home.handshake.validate_token(&session).await.unwrap());
    assert_eq!(
        home.attribution
            .device_profile("phone-grace")
            .await
            .unwrap(),
        Some(home.grace.clone())
    );
    assert!(home
        .handshake
        .current_pairing_code()
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_device_is_signed_in_until_it_is_revoked_whatever_its_token() {
    let home = home().await;
    let (session, refresh) = paired(&home, "phone-grace", "gotg", Some(&home.grace)).await;
    let signed_in = || home.handshake.device_signed_in("phone-grace");
    assert!(signed_in().await.unwrap());

    assert!(refreshed(&home, refresh).await.accepted);
    assert!(!home.handshake.validate_token(&session).await.unwrap());
    assert!(signed_in().await.unwrap(), "a refresh is no sign-out");

    home.handshake.revoke_device("phone-grace").await.unwrap();
    assert!(!signed_in().await.unwrap());
    assert!(!home
        .handshake
        .device_signed_in("never-paired")
        .await
        .unwrap());
}
