use super::*;

use async_trait::async_trait;
use pond_core::shared::domain::session_activity::{PresenceTransition, ProfilePresence};
use pond_core::shared::mocks::mock_long_task::MockLongTaskRepository;
use pond_core::shared::ports::long_task::LongTaskOwnerFilter;
use pond_core::shared::services::in_process_event_bus::InProcessEventBus;
use pond_core::user_data::domain::device::{
    DeviceId, DeviceStateChanged, DeviceStateValue, POWER_KEY,
};
use pond_core::user_data::domain::profile::{CreateProfileRequest, Role};
use pond_core::user_data::domain::recipe::AgentRecipe;
use pond_core::user_data::domain::sensor::{CameraEvent, SensorReading};
use pond_core::user_data::domain::session::IdentificationSource;
use pond_core::user_data::mocks::mock_profile::MockProfileRepository;
use pond_core::user_data::mocks::mock_settings::MockSettingsRepository;

/// The agents are handed to `queue`, so no recipe is read.
struct NoRecipes;

#[async_trait]
impl AgentRecipeRepository for NoRecipes {
    async fn list(&self) -> anyhow::Result<Vec<AgentRecipe>> {
        unreachable!("no recipe is read here")
    }
    async fn get_by_name(&self, _: &str) -> anyhow::Result<Option<AgentRecipe>> {
        unreachable!("no recipe is read here")
    }
    async fn get_by_id(&self, _: &str) -> anyhow::Result<Option<AgentRecipe>> {
        unreachable!("no recipe is read here")
    }
    async fn create(&self, _: &AgentRecipe) -> anyhow::Result<bool> {
        unreachable!("no recipe is written here")
    }
    async fn upsert(&self, _: &AgentRecipe) -> anyhow::Result<()> {
        unreachable!("no recipe is written here")
    }
    async fn delete(&self, _: &str) -> anyhow::Result<()> {
        unreachable!("no recipe is written here")
    }
}

fn role(name: &str, body: &str) -> AgentRole {
    let yaml = format!("instructions: {name} does its job.\ngiap_role:\n  tool_groups: []\n{body}");
    AgentRole::from_recipe_yaml(name, &yaml).unwrap().unwrap()
}

/// Jerry's home, where Ada has `ada_role` now.
async fn home(ada_role: Role) -> (Arc<MockProfileRepository>, String) {
    let members = Arc::new(MockProfileRepository::new());
    let mut ids = Vec::new();
    for name in ["Jerry", "Ada"] {
        let request = CreateProfileRequest {
            display_name: name.into(),
            avatar_emoji: String::new(),
        };
        ids.push(members.create(request).await.unwrap().id);
    }
    let ada = ids.remove(1);
    members.set_role(&ada, ada_role, None).await.unwrap();
    (members, ada)
}

fn arrived(member: &str) -> ProfilePresence {
    ProfilePresence {
        profile_id: member.to_string(),
        transition: PresenceTransition::Arrived,
        source: IdentificationSource::PairedDevice,
        confidence: None,
        session_id: "s".into(),
        at: Utc::now(),
    }
}

/// Which of the agents Ada saved start when everything they listen for happens.
async fn started_for(ada_role: Role) -> Vec<String> {
    let (members, ada) = home(ada_role).await;
    let tasks = Arc::new(MockLongTaskRepository::new());
    let deps = ActivationDeps {
        settings: Arc::new(MockSettingsRepository::new()),
        recipes: Arc::new(NoRecipes),
        tasks: tasks.clone(),
        profiles: members,
        bus: Arc::new(InProcessEventBus::new()),
        wake: Arc::default(),
        presence: Arc::default(),
    };
    let agents: Vec<ActivationAgent> = [
        ("porch", "{ on: camera.person, brief: b }"),
        ("heat", "{ on: sensor.temperature, above: 30, brief: b }"),
        ("lamp", "{ on: device.power, brief: b }"),
        ("hello", "{ on: presence.arrive, member: owner, brief: b }"),
    ]
    .into_iter()
    .map(|(name, event)| ActivationAgent {
        role: role(name, &format!("  activations:\n    - event: {event}\n")),
        owner_profile_id: Some(ada.clone()),
    })
    .collect();
    let now = Utc::now();
    let reading = |value: f64| {
        BusEvent::Sensor(SensorReading {
            device_id: "hall".into(),
            sensor_type: "temperature".into(),
            value,
            unit: "C".into(),
            recorded_at: now,
        })
    };
    let mut book = ActivationBook::default();
    for event in [
        BusEvent::Camera(CameraEvent {
            id: None,
            camera_id: "front".into(),
            event_type: "person".into(),
            confidence: None,
            snapshot_path: None,
            metadata: None,
            acknowledged: false,
            created_at: now,
        }),
        // Only crossing the threshold counts, so it starts below.
        reading(20.0),
        reading(31.0),
        BusEvent::Device(DeviceStateChanged {
            device_id: DeviceId::new("lamp-1"),
            key: POWER_KEY.into(),
            value: DeviceStateValue::Bool(true),
            changed_at: now,
        }),
        BusEvent::Presence(arrived(&ada)),
    ] {
        for firing in activations::firings_for_event(&agents, &event, "UTC", &mut book, now) {
            queue(&deps, &agents, &firing, &mut book).await;
        }
    }
    let queued = tasks
        .list_tasks(LongTaskOwnerFilter::Everyone, true)
        .await
        .unwrap();
    let mut started: Vec<String> = queued
        .iter()
        .map(|task| {
            task.goal()
                .split(':')
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    started.sort();
    started
}

#[tokio::test]
async fn a_guests_agent_does_not_start_on_what_the_house_saw() {
    assert_eq!(
        started_for(Role::Member).await,
        ["heat", "hello", "lamp", "porch"]
    );
    assert_eq!(
        started_for(Role::Guest).await,
        ["hello"],
        "coming home is their own business"
    );
}

#[tokio::test]
async fn a_guests_run_is_not_told_who_is_home() {
    for (ada_role, told) in [(Role::Member, true), (Role::Guest, false)] {
        let (members, ada) = home(ada_role).await;
        let jerry = members
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|member| member.id != ada)
            .unwrap();
        let presence = SharedPresence::default();
        presence.write().unwrap().record(&arrived(&jerry.id));
        let sources = BeforeHookSources {
            scheduler: None,
            weather: None,
            presence,
            profiles: members,
            settings: Arc::new(MockSettingsRepository::new()),
        };
        let greeter = role("greeter", "  hooks:\n    before: [presence]\n");
        let scope = ProfileScope::Owner(ada);
        let block = sources.block_for(&greeter, &scope, Utc::now()).await;
        assert_eq!(block.contains("Jerry"), told, "{ada_role:?}: {block}");
    }
}
