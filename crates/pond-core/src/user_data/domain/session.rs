use crate::models::domain::message::ChatMessage;
use crate::user_data::domain::message_note::MessageNote;
use crate::user_data::domain::profile::ProfileScope;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMessage {
    pub id: String,
    pub session_id: String,
    pub message: ChatMessage,
    pub created_at: DateTime<Utc>,
    /// Real prompt tokens for the turn this message completed (assistant rows only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u32>,
    /// Real completion-token count for this assistant message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u32>,
    /// Hidden reasoning-token count (the text is not stored); `None` = not counted, not zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
    /// Training feedback from the like/dislike UI; `Some(false)` excludes the row from training.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liked: Option<bool>,
    /// Where the pond's own message came from, what the turn set, a suggestion's offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<MessageNote>,
}

impl SessionMessage {
    pub fn new(id: String, session_id: String, message: ChatMessage) -> Self {
        Self {
            id,
            session_id,
            message,
            created_at: Utc::now(),
            prompt_tokens: None,
            completion_tokens: None,
            reasoning_tokens: None,
            liked: None,
            note: None,
        }
    }

    /// Attach a note; an empty one is dropped.
    pub fn with_note(mut self, note: MessageNote) -> Self {
        self.note = (!note.is_empty()).then_some(note);
        self
    }

    /// Attach the turn's real token counts (assistant rows).
    pub fn with_token_counts(mut self, prompt: Option<u32>, completion: Option<u32>) -> Self {
        self.prompt_tokens = prompt;
        self.completion_tokens = completion;
        self
    }

    /// Attach the GIAP-derived (not provider-reported) reasoning-token count.
    pub fn with_reasoning_tokens(mut self, reasoning: Option<u32>) -> Self {
        self.reasoning_tokens = reasoning;
        self
    }
}

/// Image attachment metadata; the bytes live outside `pond_system.db`, which every turn reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageAttachment {
    pub id: String,
    pub message_id: String,
    pub session_id: String,
    /// Position within its message, 0-based. Preserves "the first picture".
    pub ordinal: u32,
    pub mime_type: String,
    /// Decoded size on disk. Lets a client render a size without a fetch.
    pub byte_size: u64,
    pub created_at: DateTime<Utc>,
}

/// Evidence behind an attribution (variants strongest first); the id alone authorises nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentificationSource {
    /// A bearer token from a device paired to this member. Cryptographic.
    PairedDevice,
    /// The member said so, or picked themselves in the UI. Deliberate.
    Explicit,
    /// Above-threshold face match, anti-spoof passed; the only source with a confidence.
    Face,
    /// Voice Match on the wake phrase: personal context only, never an approval.
    Voice,
    /// Nobody has been identified. The default, and never an error.
    Unknown,
}

impl IdentificationSource {
    /// Stored form: the values in migration `0037_session_identification.sql`, and `voice` from
    /// `0077_voice_prints.sql` (an applied migration's text is fixed by its checksum).
    pub fn as_str(&self) -> &'static str {
        match self {
            IdentificationSource::PairedDevice => "paired_device",
            IdentificationSource::Explicit => "explicit",
            IdentificationSource::Face => "face",
            IdentificationSource::Voice => "voice",
            IdentificationSource::Unknown => "unknown",
        }
    }

    /// An unrecognised value is [`Unknown`](Self::Unknown), the weakest claim, not an error.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "paired_device" => IdentificationSource::PairedDevice,
            "explicit" => IdentificationSource::Explicit,
            "face" => IdentificationSource::Face,
            "voice" => IdentificationSource::Voice,
            _ => IdentificationSource::Unknown,
        }
    }

    /// Stored form and rank of every source, for adapters that compare ranks in SQL.
    pub const ALL_RANKED: &'static [(&'static str, u8)] = &[
        ("paired_device", 0),
        ("explicit", 1),
        ("face", 2),
        ("voice", 3),
        ("unknown", 4),
    ];

    /// Strength, lower is stronger. Only meaningful in comparison.
    pub fn rank(&self) -> u8 {
        match self {
            IdentificationSource::PairedDevice => 0,
            IdentificationSource::Explicit => 1,
            IdentificationSource::Face => 2,
            IdentificationSource::Voice => 3,
            IdentificationSource::Unknown => 4,
        }
    }
}

/// A session's attribution: who, and on what evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionIdentity {
    /// `None` means unattributed. It does NOT mean "the primary member".
    pub profile_id: Option<String>,
    pub source: IdentificationSource,
    /// Set only for [`Face`](IdentificationSource::Face).
    pub confidence: Option<f32>,
}

impl SessionIdentity {
    /// The unattributed identity. What every existing session reads as.
    pub fn unknown() -> Self {
        Self {
            profile_id: None,
            source: IdentificationSource::Unknown,
            confidence: None,
        }
    }

    /// Whether this replaces `existing`: a weaker source never overrides a stronger one, but equal
    /// strength does, so a fresh face match can re-identify.
    pub fn supersedes(&self, existing: &SessionIdentity) -> bool {
        self.source.rank() <= existing.source.rank()
    }
}

/// Who is asking for a conversation, known from their device and never from the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionReader {
    pub scope: ProfileScope,
    /// A member who is not a guest, or the pond's own screen. A guest with a profile resolves to
    /// `Owner` like anyone else, so `scope` alone can't say.
    pub is_member: bool,
    pub device_id: Option<String>,
}

impl SessionReader {
    /// Whether they may read this conversation: their own, or nobody's. A guest, or a device linked
    /// to nobody, reads nobody's only where it was begun on that very device; one with no recorded
    /// device is the members'. A named member narrows even without evidence, since a read must
    /// never widen on doubt.
    pub fn reads(&self, session: &Session) -> bool {
        match (session.profile_id.as_deref(), &self.scope) {
            (_, ProfileScope::Household) => true,
            (Some(owner), ProfileScope::Owner(caller)) => owner == caller,
            (Some(_), ProfileScope::Guest) => false,
            (None, _) => {
                self.is_member
                    || (self.device_id.is_some() && self.device_id == session.surface_device_id)
            }
        }
    }
}

/// How far batch memory extraction has read into one conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionCursor {
    /// Newest message covered. `None` = never examined ("examined, found nothing" has a stamp).
    pub through_message_id: Option<String>,
    /// When the walk last looked at this conversation, successfully or not.
    pub extracted_at: Option<DateTime<Utc>>,
    /// Consecutive unparseable replies at the current watermark; reset whenever it moves.
    pub attempts: u32,
}

impl ExtractionCursor {
    /// A conversation nobody has read yet. What every existing session reads as.
    pub fn unstarted() -> Self {
        Self {
            through_message_id: None,
            extracted_at: None,
            attempts: 0,
        }
    }
}

/// A person's message with no reply stored after it: what a stop in the middle of a turn leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutTurn {
    pub session_id: String,
    pub message_id: String,
    pub text: String,
}

/// A message sent under a phone's own id ([`ChatSend`]) whose turn never ended: the pond stopped
/// in the middle of it. What it had done is not known, so it must never be run a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutSend {
    pub session_id: String,
    pub message_id: String,
    pub run_id: Option<String>,
}

/// What became of a message a phone sent under its own id. Ids only, never the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSend {
    /// The device the token proved; with `client_message_id`, the key.
    pub device_id: String,
    pub client_message_id: String,
    pub session_id: Option<String>,
    /// The stored user row. `None` for an answer to a question, or a message stopped before it
    /// was saved.
    pub message_id: Option<String>,
    pub run_id: Option<String>,
    /// The question batch the words answered, when they started no turn.
    pub batch_id: Option<String>,
}

/// Where a conversation was started, so each screen can list its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSurface {
    /// The phone app.
    Phone,
    /// The desktop app on another computer.
    Desktop,
    /// The command line.
    Cli,
    /// The pond's own screen or a browser on it, where no paired device is on the request.
    Pond,
    /// Spoken to the pond in the room.
    Room,
    /// A schedule's run.
    Schedule,
    /// The thread the pond writes its own results and suggestions into.
    Goose,
}

impl SessionSurface {
    pub const ALL: [SessionSurface; 7] = [
        SessionSurface::Phone,
        SessionSurface::Desktop,
        SessionSurface::Cli,
        SessionSurface::Pond,
        SessionSurface::Room,
        SessionSurface::Schedule,
        SessionSurface::Goose,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SessionSurface::Phone => "phone",
            SessionSurface::Desktop => "desktop",
            SessionSurface::Cli => "cli",
            SessionSurface::Pond => "pond",
            SessionSurface::Room => "room",
            SessionSurface::Schedule => "schedule",
            SessionSurface::Goose => "goose",
        }
    }

    pub fn parse(stored: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == stored)
    }

    /// The surface a paired device's `device_type` speaks for; `None` for anything else.
    pub fn of_device_type(device_type: &str) -> Option<Self> {
        match device_type {
            "gotg" => Some(SessionSurface::Phone),
            "desktop" => Some(SessionSurface::Desktop),
            "cli" => Some(SessionSurface::Cli),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: Option<String>,
    /// `None` = unattributed; see [`SessionIdentity`] for how far to trust a `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub total_prompt_tokens: u32,
    #[serde(default)]
    pub total_completion_tokens: u32,
    /// The model most recently used in this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    /// `None` for a conversation begun before surfaces were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<SessionSurface>,
    /// The paired device that began it; never sent to a client, which is told only whether it was its own.
    #[serde(default, skip_serializing)]
    pub surface_device_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Session {
    pub fn new(id: String) -> Self {
        let now = Utc::now();
        Self {
            id,
            title: None,
            profile_id: None,
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            model_name: None,
            surface: None,
            surface_device_id: None,
            created_at: now,
            updated_at: now,
        }
    }
}

#[cfg(test)]
mod session_identity_tests {
    use super::*;
    use crate::user_data::domain::profile::{EXEMPLAR_OWNER_ID, SECOND_EXEMPLAR_OWNER_ID};

    #[test]
    fn every_surface_round_trips_through_its_stored_form() {
        for surface in SessionSurface::ALL {
            assert_eq!(SessionSurface::parse(surface.as_str()), Some(surface));
        }
        assert_eq!(SessionSurface::parse("somewhere"), None);
        assert_eq!(
            SessionSurface::of_device_type("gotg"),
            Some(SessionSurface::Phone)
        );
        assert_eq!(SessionSurface::of_device_type("light"), None);
    }

    #[test]
    fn every_source_round_trips_through_its_stored_form() {
        for source in [
            IdentificationSource::PairedDevice,
            IdentificationSource::Explicit,
            IdentificationSource::Face,
            IdentificationSource::Unknown,
        ] {
            assert_eq!(IdentificationSource::parse(source.as_str()), source);
        }
    }

    #[test]
    fn an_unrecognised_stored_source_degrades_to_unknown() {
        assert_eq!(
            IdentificationSource::parse("voice_print"),
            IdentificationSource::Unknown
        );
        assert_eq!(
            IdentificationSource::parse(""),
            IdentificationSource::Unknown
        );
        assert_eq!(
            IdentificationSource::parse("PAIRED_DEVICE"),
            IdentificationSource::Unknown
        );
    }

    #[test]
    fn sources_rank_strongest_first() {
        assert!(
            IdentificationSource::PairedDevice.rank() < IdentificationSource::Explicit.rank(),
            "a signed token outranks someone typing a name"
        );
        assert!(
            IdentificationSource::Explicit.rank() < IdentificationSource::Face.rank(),
            "a deliberate choice outranks a probabilistic match"
        );
        assert!(
            IdentificationSource::Face.rank() < IdentificationSource::Unknown.rank(),
            "any evidence outranks none"
        );
    }

    fn identity(source: IdentificationSource, who: &str) -> SessionIdentity {
        SessionIdentity {
            profile_id: Some(who.to_string()),
            source,
            confidence: None,
        }
    }

    #[test]
    fn a_face_match_cannot_take_over_a_paired_device_session() {
        let phone = identity(IdentificationSource::PairedDevice, "jerry");
        let passerby = identity(IdentificationSource::Face, "liz");
        assert!(!passerby.supersedes(&phone));
        assert!(phone.supersedes(&passerby));
    }

    #[test]
    fn anything_supersedes_an_unattributed_session() {
        let nobody = SessionIdentity::unknown();
        assert_eq!(nobody.profile_id, None);
        for source in [
            IdentificationSource::PairedDevice,
            IdentificationSource::Explicit,
            IdentificationSource::Face,
        ] {
            assert!(identity(source, "jerry").supersedes(&nobody));
        }
    }

    #[test]
    fn equal_strength_supersedes_so_re_identification_works() {
        let first = identity(IdentificationSource::Face, "jerry");
        let corrected = identity(IdentificationSource::Face, "liz");
        assert!(corrected.supersedes(&first));
    }

    #[test]
    fn a_new_session_is_unattributed() {
        assert_eq!(Session::new("s1".to_string()).profile_id, None);
    }

    fn reader(scope: ProfileScope, is_member: bool, device: Option<&str>) -> SessionReader {
        SessionReader {
            scope,
            is_member,
            device_id: device.map(str::to_owned),
        }
    }

    fn conversation(owner: Option<&str>, began_on: Option<&str>) -> Session {
        Session {
            profile_id: owner.map(str::to_owned),
            surface_device_id: began_on.map(str::to_owned),
            ..Session::new("s".into())
        }
    }

    #[test]
    fn a_members_conversation_is_read_by_them_and_the_household_only() {
        let theirs = conversation(Some(EXEMPLAR_OWNER_ID), Some("phone"));
        let owner = |id: &str| ProfileScope::Owner(id.into());
        assert!(reader(owner(EXEMPLAR_OWNER_ID), true, None).reads(&theirs));
        // A guest reads their own too.
        assert!(reader(owner(EXEMPLAR_OWNER_ID), false, None).reads(&theirs));
        assert!(reader(ProfileScope::Household, true, None).reads(&theirs));
        for device in [None, Some("phone")] {
            assert!(!reader(owner(SECOND_EXEMPLAR_OWNER_ID), true, device).reads(&theirs));
            assert!(!reader(ProfileScope::Guest, true, device).reads(&theirs));
            assert!(!reader(ProfileScope::Guest, false, device).reads(&theirs));
        }
    }

    #[test]
    fn nobodys_conversation_is_the_members_and_the_device_it_began_on() {
        let linked = || ProfileScope::Owner(EXEMPLAR_OWNER_ID.into());
        for began_on in [None, Some("tablet")] {
            let nobodys = conversation(None, began_on);
            assert!(reader(linked(), true, Some("phone")).reads(&nobodys));
            assert!(reader(ProfileScope::Household, true, None).reads(&nobodys));
            // The pond's own screen, linked to nobody.
            assert!(reader(ProfileScope::Guest, true, Some("screen")).reads(&nobodys));
            for scope in [linked(), ProfileScope::Guest] {
                assert!(!reader(scope.clone(), false, Some("phone")).reads(&nobodys));
                assert!(
                    !reader(scope.clone(), false, None).reads(&nobodys),
                    "two missing devices are not the same device"
                );
                assert_eq!(
                    reader(scope, false, Some("tablet")).reads(&nobodys),
                    began_on.is_some()
                );
            }
        }
    }

    #[test]
    fn the_ranked_table_agrees_with_rank_and_covers_every_source() {
        for source in [
            IdentificationSource::PairedDevice,
            IdentificationSource::Explicit,
            IdentificationSource::Face,
            IdentificationSource::Voice,
            IdentificationSource::Unknown,
        ] {
            let entry = IdentificationSource::ALL_RANKED
                .iter()
                .find(|(name, _)| *name == source.as_str())
                .unwrap_or_else(|| panic!("ALL_RANKED is missing {}", source.as_str()));
            assert_eq!(
                entry.1,
                source.rank(),
                "ALL_RANKED and rank() disagree about {}",
                source.as_str()
            );
        }
        assert_eq!(
            IdentificationSource::ALL_RANKED.len(),
            5,
            "a new source was added without a rank for the SQL comparison"
        );
    }
}
