//! A turn a stop cut off leaves the person's message stored with no reply. When the pond is
//! back it answers that message again, once, as an ordinary turn.

use std::sync::Arc;

use pond_api::routes::answer_cut_turns;
use pond_core::mcp::mocks::mock_member_notifier::MockMemberNotifier;
use pond_core::mcp::mocks::mock_notification_sender::{Delivery, MockNotificationSender};
use pond_core::models::domain::message::{ChatMessage, Role};
use pond_core::models::ports::agent::Agent;
use pond_core::shared::mocks::mock_agent::MockAgent;
use pond_core::user_data::domain::message_note::MessageNote;
use pond_core::user_data::domain::profile::{CreateProfileRequest, ProfileScope};
use pond_core::user_data::domain::session::{
    IdentificationSource, SessionIdentity, SessionMessage, SessionSurface,
};
use pond_core::user_data::ports::session_storage::SessionStorage;

async fn said(sessions: &dyn SessionStorage, session: &str, id: &str, message: ChatMessage) {
    sessions
        .add_message(
            session.to_string(),
            SessionMessage::new(id.to_string(), session.to_string(), message),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_message_left_without_a_reply_is_answered_once_the_pond_is_back() {
    let built = pond_api::test_support::app_state().await;
    let state = Arc::new(built.state);
    let sessions = state.session_storage.clone();
    for id in ["cut", "answered"] {
        sessions.create_session(id.to_string()).await.unwrap();
    }
    said(
        sessions.as_ref(),
        "cut",
        "c1",
        ChatMessage::user("What is on today?"),
    )
    .await;
    said(sessions.as_ref(), "answered", "a1", ChatMessage::user("Hi")).await;
    said(
        sessions.as_ref(),
        "answered",
        "a2",
        ChatMessage::assistant("Hello"),
    )
    .await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);

    assert_eq!(answer_cut_turns(state.clone(), since).await, 1);

    let kept = sessions.get_messages("cut").await.unwrap();
    let roles: Vec<&Role> = kept.iter().map(|m| &m.message.role).collect();
    assert_eq!(roles.first(), Some(&&Role::User));
    assert_eq!(roles.last(), Some(&&Role::Assistant), "{kept:?}");
    assert_eq!(
        kept.iter().filter(|m| m.message.role == Role::User).count(),
        1,
        "the message is stored once, not twice"
    );
    assert_eq!(kept[0].message.content, "What is on today?");
    assert_eq!(sessions.get_messages("answered").await.unwrap().len(), 2);

    assert_eq!(
        answer_cut_turns(state, since).await,
        0,
        "an answered turn is not answered again"
    );
}

/// The notice opens the conversation, so only whoever may read it is told.
#[tokio::test]
async fn whoever_a_cut_turn_was_for_is_told_it_was_answered() {
    let built = pond_api::test_support::app_state().await;
    let mut state = built.state;
    let liz = state
        .profile_repo
        .create(CreateProfileRequest {
            display_name: "Liz".into(),
            avatar_emoji: "duck".into(),
        })
        .await
        .unwrap()
        .id;
    let sender = Arc::new(MockNotificationSender::new());
    let members = Arc::new(MockMemberNotifier::new().with_devices(&liz, &["liz-phone"]));
    state.notification_sender = Some(sender.clone());
    state.member_notifier = Some(members.clone());
    let state = Arc::new(state);
    let sessions = state.session_storage.clone();
    for (id, device) in [("lizs", None), ("tablets", Some("tablet")), ("ponds", None)] {
        sessions.create_session(id.to_string()).await.unwrap();
        if device.is_some() {
            sessions
                .mark_surface(id, SessionSurface::Phone, device)
                .await
                .unwrap();
        }
        said(sessions.as_ref(), id, id, ChatMessage::user("And today?")).await;
    }
    let hers = SessionIdentity {
        profile_id: Some(liz.clone()),
        source: IdentificationSource::PairedDevice,
        confidence: None,
    };
    sessions.set_session_identity("lizs", &hers).await.unwrap();

    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    assert_eq!(answer_cut_turns(state, since).await, 3);

    let told: Vec<(String, String)> = members
        .sent()
        .into_iter()
        .map(|(member, notice)| (member, notice.id))
        .collect();
    assert_eq!(told, [(liz, "cut-turn-lizs".to_string())]);
    let mut others: Vec<(String, bool, String)> = sender
        .sent()
        .into_iter()
        .map(|(how, notice)| (notice.id, how == Delivery::Send, notice.target))
        .collect();
    others.sort();
    assert_eq!(
        others,
        [
            ("cut-turn-ponds".to_string(), false, "broadcast".to_string()),
            ("cut-turn-tablets".to_string(), true, "tablet".to_string()),
        ]
    );
}

/// A locked phone's turn leaves its conversation nobody's. Answered again as the household's, the
/// reply would wait there for whoever holds the locked phone next.
#[tokio::test]
async fn a_locked_phones_cut_turn_is_answered_as_nobodys() {
    for (surface, device, scope, locked) in [
        (SessionSurface::Phone, Some("p1"), ProfileScope::Guest, true),
        (SessionSurface::Pond, None, ProfileScope::Household, false),
    ] {
        let built = pond_api::test_support::app_state().await;
        let mut state = built.state;
        let agent = Arc::new(MockAgent::new());
        let engine: Arc<dyn Agent> = agent.clone();
        state.agent = engine;
        let sessions = state.session_storage.clone();
        sessions.create_session("cut".into()).await.unwrap();
        sessions.mark_surface("cut", surface, device).await.unwrap();
        let asked = ChatMessage::user("What's on my calendar?");
        said(sessions.as_ref(), "cut", "c1", asked).await;

        let since = chrono::Utc::now() - chrono::Duration::minutes(60);
        assert_eq!(answer_cut_turns(Arc::new(state), since).await, 1);

        let request = agent.last_request().expect("it was answered");
        assert_eq!(request.profile_scope, scope, "{surface:?}");
        assert_eq!(request.device_locked, locked, "{surface:?}");
    }
}

/// A tablet may say Liz is using it, and the pond keeps that, but it proves nothing: the pond does
/// not answer the tablet's words with her data because a stop came between.
#[tokio::test]
async fn a_cut_turn_is_answered_as_a_member_only_where_that_was_proved() {
    for (source, proved) in [
        (IdentificationSource::Explicit, false),
        (IdentificationSource::Face, true),
        (IdentificationSource::PairedDevice, true),
    ] {
        let built = pond_api::test_support::app_state().await;
        let mut state = built.state;
        let agent = Arc::new(MockAgent::new());
        let engine: Arc<dyn Agent> = agent.clone();
        state.agent = engine;
        let member = |name: &str| CreateProfileRequest {
            display_name: name.into(),
            avatar_emoji: "duck".into(),
        };
        let liz = state.profile_repo.create(member("Liz")).await.unwrap().id;
        state.profile_repo.create(member("Jerry")).await.unwrap();
        let sessions = state.session_storage.clone();
        sessions.create_session("cut".into()).await.unwrap();
        sessions
            .mark_surface("cut", SessionSurface::Phone, Some("tablet"))
            .await
            .unwrap();
        let named = SessionIdentity {
            profile_id: Some(liz.clone()),
            source,
            confidence: None,
        };
        sessions.set_session_identity("cut", &named).await.unwrap();
        let asked = ChatMessage::user("What's on my calendar?");
        said(sessions.as_ref(), "cut", "c1", asked).await;

        let since = chrono::Utc::now() - chrono::Duration::minutes(60);
        assert_eq!(answer_cut_turns(Arc::new(state), since).await, 1);
        let expected = match proved {
            true => ProfileScope::Owner(liz),
            false => ProfileScope::Guest,
        };
        let request = agent.last_request().expect("it was answered");
        assert_eq!(request.profile_scope, expected, "{source:?}");
    }
}

/// What was spoken is stored as the transcriber's guess, before its reply is ready, whatever the
/// conversation began as; what was typed is answered even in one begun in the room.
#[tokio::test]
async fn a_spoken_request_is_left_as_it_is_and_a_typed_one_is_answered() {
    let built = pond_api::test_support::app_state().await;
    let state = Arc::new(built.state);
    let sessions = state.session_storage.clone();
    let spoken = MessageNote {
        spoken: true,
        ..MessageNote::default()
    };
    for (session, surface, note) in [
        ("room-spoken", SessionSurface::Room, Some(spoken.clone())),
        ("desktop-spoken", SessionSurface::Desktop, Some(spoken)),
        ("room-typed", SessionSurface::Room, None),
    ] {
        sessions.create_session(session.to_string()).await.unwrap();
        sessions.mark_surface(session, surface, None).await.unwrap();
        let mut row = SessionMessage::new(
            format!("{session}-1"),
            session.to_string(),
            ChatMessage::user("What is on two day?"),
        );
        row.note = note;
        sessions
            .add_message(session.to_string(), row)
            .await
            .unwrap();
    }
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);

    assert_eq!(answer_cut_turns(state, since).await, 1);

    for session in ["room-spoken", "desktop-spoken"] {
        let kept = sessions.get_messages(session).await.unwrap();
        assert_eq!(kept.len(), 1, "nor is it removed: {kept:?}");
        assert_eq!(kept[0].id, format!("{session}-1"));
    }
    let typed = sessions.get_messages("room-typed").await.unwrap();
    assert_eq!(typed.last().unwrap().message.role, Role::Assistant);
}

/// Its recording went with the stop, and the mark that stands for it asks nothing.
#[tokio::test]
async fn a_voice_note_without_its_recording_is_left_as_it_is() {
    let built = pond_api::test_support::app_state().await;
    let state = Arc::new(built.state);
    let sessions = state.session_storage.clone();
    sessions.create_session("noted".to_string()).await.unwrap();
    let note = ChatMessage::user("[Voice note]");
    said(sessions.as_ref(), "noted", "n1", note).await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);

    assert_eq!(answer_cut_turns(state, since).await, 0);

    let kept = sessions.get_messages("noted").await.unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].id, "n1");
}
