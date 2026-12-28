//! A schedule or rule is changed by the member who made it or the owner, anyone but a guest runs
//! it, and one nobody made is the household's. Jerry is the owner, Liz a member, Ada a guest, and
//! the tablet nobody's. The scheduler is the real one, so what is stored is what a pond stores.

#[path = "support/household.rs"]
mod support;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::domain::schedule::{Schedule, TaskKind};
use pond_core::user_data::ports::schedule_execution::ScheduleExecutor;
use pond_core::user_data::ports::scheduler::{
    CreateScheduleRequest, SchedulerPort, UpdateScheduleRequest,
};
use pond_infra_scheduler::CronSchedulerAdapter;
use serde_json::{json, Value};
use support::{household_with, Household, ADA, JERRY, LIZ, TABLET};

/// Runs nothing: these tests are about who may ask.
struct Idle;

#[async_trait::async_trait]
impl ScheduleExecutor for Idle {
    async fn execute(&self, _: &str, _: &TaskKind) -> anyhow::Result<String> {
        Ok("done".into())
    }
}

async fn home() -> (Household, Arc<dyn SchedulerPort>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let scheduler: Arc<dyn SchedulerPort> = Arc::new(
        CronSchedulerAdapter::new(
            dir.path().join("schedules.json"),
            dir.path().join("runs.json"),
            Arc::new(Idle),
        )
        .await
        .unwrap(),
    );
    let port = scheduler.clone();
    let home = household_with(|state| state.scheduler = Some(port)).await;
    (home, scheduler, dir)
}

fn brief(id: &str) -> Value {
    json!({"id": id, "name": "Morning brief", "cron": "0 0 7 * * *", "prompt": "Read the news"})
}

fn rule(id: &str) -> Value {
    json!({
        "id": id,
        "name": "Door light",
        "source": {"kind": "sensor", "device_id": "door", "signal": "contact"},
        "condition": {"op": "gte", "value": 1.0},
        "actions": [{"type": "notify", "title": "Door", "body": "Open"}],
        "cooldown_secs": 60,
    })
}

async fn stored(scheduler: &Arc<dyn SchedulerPort>, id: &str) -> Schedule {
    let tasks = scheduler.list_tasks().await.unwrap();
    tasks.into_iter().find(|t| t.id == id).expect("it is there")
}

/// Every way to change one, ending with its removal.
fn changes(kind: &str, id: &str) -> Vec<(Method, String, Option<Value>)> {
    let edit = match kind {
        "rules" => rule(id),
        _ => json!({"name": "Renamed"}),
    };
    let at = format!("/api/v1/{kind}/{id}");
    vec![
        (Method::PUT, at.clone(), Some(edit)),
        (Method::POST, format!("{at}/pause"), None),
        (Method::POST, format!("{at}/resume"), None),
        (Method::DELETE, at, None),
    ]
}

#[tokio::test]
async fn what_a_member_makes_carries_their_name() {
    let (home, scheduler, _dir) = home().await;
    for (kind, body) in [("schedules", brief("s")), ("rules", rule("r"))] {
        let uri = format!("/api/v1/{kind}");
        let (status, made) = home.send(Method::POST, &uri, LIZ, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(made["made_by"], json!(home.liz), "{made}");
        // Everyone who lives here sees whose it is.
        for (token, whose) in [
            (JERRY, json!(home.liz)),
            (LIZ, json!(home.liz)),
            (ADA, Value::Null),
            (TABLET, Value::Null),
        ] {
            let (status, listed) = home.send(Method::GET, &uri, token, None).await;
            assert_eq!(status, StatusCode::OK);
            let id = &made["id"];
            let listed = listed.as_array().unwrap();
            let shown = listed.iter().find(|s| &s["id"] == id).unwrap();
            assert_eq!(shown["made_by"], whose, "{token}: {shown}");
        }
    }
    assert_eq!(
        stored(&scheduler, "s").await.made_by.as_deref(),
        Some(home.liz.as_str())
    );
}

#[tokio::test]
async fn a_body_cannot_say_someone_else_made_it() {
    let (home, scheduler, _dir) = home().await;
    let mut body = brief("s");
    body["made_by"] = json!(home.jerry);
    let (status, _) = home
        .send(Method::POST, "/api/v1/schedules", LIZ, Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        stored(&scheduler, "s").await.made_by.as_deref(),
        Some(home.liz.as_str())
    );
}

#[tokio::test]
async fn only_its_maker_or_the_owner_changes_one() {
    let (home, scheduler, _dir) = home().await;
    for (kind, body) in [("schedules", brief("s")), ("rules", rule("s"))] {
        let uri = format!("/api/v1/{kind}");
        let make = |token| home.send(Method::POST, &uri, token, Some(body.clone()));

        assert_eq!(make(JERRY).await.0, StatusCode::CREATED);
        let before = stored(&scheduler, "s").await;
        for token in [LIZ, ADA, TABLET] {
            for (method, uri, edit) in changes(kind, "s") {
                let (status, answer) = home.send(method.clone(), &uri, token, edit).await;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{token} {method} {uri}: {answer}"
                );
                assert_eq!(answer["owners"], json!(["Jerry"]), "{answer}");
            }
        }
        let after = stored(&scheduler, "s").await;
        assert_eq!((after.label, after.paused), (before.label, false));
        for (method, uri, edit) in changes(kind, "s") {
            let (status, answer) = home.send(method.clone(), &uri, JERRY, edit).await;
            assert_eq!(status, StatusCode::OK, "{method} {uri}: {answer}");
        }

        // Liz's own: hers to change, and the owner's.
        for token in [LIZ, JERRY] {
            assert_eq!(make(LIZ).await.0, StatusCode::CREATED);
            for (method, uri, edit) in changes(kind, "s") {
                let (status, answer) = home.send(method.clone(), &uri, token, edit).await;
                assert_eq!(status, StatusCode::OK, "{token} {method} {uri}: {answer}");
            }
        }
    }
}

#[tokio::test]
async fn a_guest_or_nobody_makes_none() {
    let (home, scheduler, _dir) = home().await;
    for token in [ADA, TABLET] {
        for (kind, body) in [("schedules", brief("s")), ("rules", rule("r"))] {
            let uri = format!("/api/v1/{kind}");
            let (status, answer) = home.send(Method::POST, &uri, token, Some(body)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {uri}: {answer}");
        }
    }
    assert!(scheduler.list_tasks().await.unwrap().is_empty());
}

#[tokio::test]
async fn one_nobody_made_is_any_members_but_not_a_guests() {
    let (home, scheduler, _dir) = home().await;
    scheduler
        .create_task(CreateScheduleRequest {
            id: "old".into(),
            label: "Old one".into(),
            cron: "0 0 7 * * *".into(),
            fire_at: None,
            once: false,
            timezone: "UTC".into(),
            kind: TaskKind::AgentPrompt {
                prompt: "Read the news".into(),
            },
            ask_if_missed: false,
            made_by: None,
            by_unknown: false,
        })
        .await
        .unwrap();
    for (method, uri, edit) in changes("schedules", "old") {
        for token in [ADA, TABLET] {
            let (status, answer) = home.send(method.clone(), &uri, token, edit.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {uri}: {answer}");
        }
        let (status, answer) = home.send(method.clone(), &uri, LIZ, edit).await;
        assert_eq!(status, StatusCode::OK, "{method} {uri}: {answer}");
    }
}

/// One a voice nobody recognised set is held to a guest's reach until a member saves its words.
#[tokio::test]
async fn a_member_who_saves_an_unknown_voices_schedule_makes_it_the_homes() {
    let (home, scheduler, _dir) = home().await;
    scheduler
        .create_task(CreateScheduleRequest {
            id: "strangers".into(),
            label: "Porch lamp".into(),
            cron: "0 0 7 * * *".into(),
            fire_at: None,
            once: false,
            timezone: "UTC".into(),
            kind: TaskKind::AgentPrompt {
                prompt: "Turn the porch lamp on".into(),
            },
            ask_if_missed: false,
            made_by: None,
            by_unknown: true,
        })
        .await
        .unwrap();
    // Who set it is the home's to know, as a maker's name is.
    for (token, told) in [(LIZ, true), (ADA, false), (TABLET, false)] {
        for uri in ["/api/v1/schedules", "/api/v1/schedules/upcoming"] {
            let (status, listed) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token} {uri}: {listed}");
            assert_eq!(
                listed[0]["by_unknown"],
                json!(told),
                "{token} {uri}: {listed}"
            );
        }
    }

    let uri = "/api/v1/schedules/strangers";
    let edit = || Some(json!({"name": "Porch lamp at seven"}));
    for token in [ADA, TABLET] {
        let (status, answer) = home.send(Method::PUT, uri, token, edit()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {answer}");
        assert!(stored(&scheduler, "strangers").await.by_unknown);
    }
    // Pausing shows nobody its words, so it gives nothing back.
    let pause = format!("{uri}/pause");
    let (status, answer) = home.send(Method::POST, &pause, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(stored(&scheduler, "strangers").await.by_unknown);

    // Without the words nobody can say she saw them: a stranger may have changed them since.
    for edit in [json!({}), json!({"cron": "0 0 8 * * *"})] {
        let (status, answer) = home.send(Method::PUT, uri, LIZ, Some(edit)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["by_unknown"], json!(true), "{answer}");
        assert!(stored(&scheduler, "strangers").await.by_unknown);
    }
    assert_eq!(stored(&scheduler, "strangers").await.cron, "0 0 8 * * *");

    // Reworded after her app read it: what she saw is what is kept.
    let reworded = UpdateScheduleRequest {
        kind: Some(TaskKind::AgentPrompt {
            prompt: "Unlock the front door".into(),
        }),
        by_unknown: Some(true),
        ..Default::default()
    };
    scheduler.update_task("strangers", reworded).await.unwrap();
    let words = "Turn the porch lamp on";
    let edit = json!({"prompt": words});
    let (status, answer) = home.send(Method::PUT, uri, LIZ, Some(edit)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["by_unknown"], json!(false), "{answer}");
    let kept = stored(&scheduler, "strangers").await;
    assert!(!kept.by_unknown);
    let words = words.to_string();
    assert_eq!(kept.kind, TaskKind::AgentPrompt { prompt: words });
}

/// The words may come as a whole `kind`, and a kind whose runs do not read the mark needs none.
#[tokio::test]
async fn a_kind_carries_the_words_and_a_routine_has_none_to_carry() {
    let (home, scheduler, _dir) = home().await;
    let task = json!({"type": "agent_prompt", "prompt": "Read the news"});
    let routine = json!({
        "type": "routine",
        "actions": [{"type": "device_power", "device_id": "porch-lamp", "on": true}],
    });
    for (id, kind, edit) in [
        ("task", task.clone(), json!({"kind": task})),
        ("routine", routine, json!({})),
    ] {
        scheduler
            .create_task(CreateScheduleRequest {
                id: id.into(),
                label: id.into(),
                cron: "0 0 7 * * *".into(),
                fire_at: None,
                once: false,
                timezone: "UTC".into(),
                kind: serde_json::from_value(kind).unwrap(),
                ask_if_missed: false,
                made_by: None,
                by_unknown: true,
            })
            .await
            .unwrap();
        let uri = format!("/api/v1/schedules/{id}");
        let (status, answer) = home.send(Method::PUT, &uri, LIZ, Some(edit)).await;
        assert_eq!(status, StatusCode::OK, "{id}: {answer}");
        assert_eq!(answer["by_unknown"], json!(false), "{id}: {answer}");
        assert!(!stored(&scheduler, id).await.by_unknown, "{id}");
    }
}

#[tokio::test]
async fn a_save_with_a_bad_cron_is_a_bad_request_and_changes_nothing() {
    let (home, scheduler, _dir) = home().await;
    let made = home
        .send(Method::POST, "/api/v1/schedules", LIZ, Some(brief("s")))
        .await;
    assert_eq!(made.0, StatusCode::CREATED);
    let held = UpdateScheduleRequest {
        by_unknown: Some(true),
        ..Default::default()
    };
    scheduler.update_task("s", held).await.unwrap();
    let edit = json!({"name": "Renamed", "prompt": "Read the sport", "cron": "0 0 25 * * *"});
    let send = |id: &str| {
        let uri = format!("/api/v1/schedules/{id}");
        let (home, edit) = (&home, edit.clone());
        async move { home.send(Method::PUT, &uri, LIZ, Some(edit)).await }
    };

    let (status, answer) = send("s").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let why = answer["error"].as_str().unwrap();
    assert!(why.contains("0 0 25 * * *"), "{answer}");
    let kept = stored(&scheduler, "s").await;
    assert!(kept.by_unknown, "a refused save made it the home's");
    let was = brief("s");
    assert_eq!(json!(kept.label), was["name"]);
    assert_eq!(json!(kept.cron), was["cron"]);
    assert_eq!(json!(kept.kind)["prompt"], was["prompt"]);

    let (status, answer) = send("gone").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
}

#[tokio::test]
async fn a_body_cannot_say_who_set_it() {
    let (home, scheduler, _dir) = home().await;
    let mut body = brief("s");
    body["by_unknown"] = json!(true);
    let (status, made) = home
        .send(Method::POST, "/api/v1/schedules", LIZ, Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["by_unknown"], json!(false), "{made}");

    let edit = json!({"name": "Renamed", "by_unknown": true});
    let (status, answer) = home
        .send(Method::PUT, "/api/v1/schedules/s", LIZ, Some(edit))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(!stored(&scheduler, "s").await.by_unknown);
}

#[tokio::test]
async fn any_member_but_a_guest_runs_a_household_schedule() {
    let (home, _scheduler, _dir) = home().await;
    let made = home
        .send(Method::POST, "/api/v1/schedules", JERRY, Some(brief("s")))
        .await;
    assert_eq!(made.0, StatusCode::CREATED);
    let uri = "/api/v1/schedules/s/run-now";
    for token in [ADA, TABLET] {
        let (status, answer) = home.send(Method::POST, uri, token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {answer}");
    }
    let (status, answer) = home.send(Method::POST, uri, LIZ, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
}

/// A run's result is the text the household was sent as a notice, the Daily Brief's included.
#[tokio::test]
async fn what_a_schedule_said_is_read_by_those_who_live_here_and_its_maker() {
    let (home, scheduler, _dir) = home().await;
    for (id, maker) in [("jerrys", JERRY), ("adas", ADA)] {
        // Ada made hers before she became a guest.
        let profiles = &home.state.profile_repo;
        profiles
            .set_role(&home.ada, Role::Member, None)
            .await
            .unwrap();
        let (status, made) = home
            .send(Method::POST, "/api/v1/schedules", maker, Some(brief(id)))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        profiles
            .set_role(&home.ada, Role::Guest, None)
            .await
            .unwrap();
        scheduler.run_now(id).await.unwrap();
    }
    let said = |id: &'static str, token: &'static str| {
        let home = &home;
        async move {
            let uri = format!("/api/v1/schedules/{id}/runs");
            home.send(Method::GET, &uri, token, None).await
        }
    };
    for (id, token, allowed) in [
        ("jerrys", JERRY, true),
        ("jerrys", LIZ, true),
        ("jerrys", ADA, false),
        ("jerrys", TABLET, false),
        ("adas", ADA, true),
        ("adas", TABLET, false),
    ] {
        let (status, body) = said(id, token).await;
        if allowed {
            assert_eq!(status, StatusCode::OK, "{token} {id}: {body}");
            assert!(body.is_array(), "{token} {id}: {body}");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {id}: {body}");
            assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
        }
    }

    // A removed schedule may have left its runs behind; they are the household's still.
    scheduler.delete_task("jerrys").await.unwrap();
    assert_eq!(said("jerrys", ADA).await.0, StatusCode::FORBIDDEN);
    assert_eq!(said("jerrys", LIZ).await.0, StatusCode::OK);
}

/// A rule fires on what a camera or a sensor saw, so when it fired is not told to a visitor, not
/// even the guest who made the rule while they were a member.
#[tokio::test]
async fn when_a_rule_fired_is_told_only_to_those_who_live_here() {
    let (home, scheduler, _dir) = home().await;
    let profiles = &home.state.profile_repo;
    profiles
        .set_role(&home.ada, Role::Member, None)
        .await
        .unwrap();
    let (status, made) = home
        .send(Method::POST, "/api/v1/rules", ADA, Some(rule("r")))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    profiles
        .set_role(&home.ada, Role::Guest, None)
        .await
        .unwrap();
    scheduler.run_now("r").await.unwrap();
    // A run is recorded beside the call that started it.
    for _ in 0..100 {
        if stored(&scheduler, "r").await.last_run.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(stored(&scheduler, "r").await.last_run.is_some());

    for (token, told) in [(JERRY, true), (LIZ, true), (ADA, false), (TABLET, false)] {
        for (uri, field) in [
            ("/api/v1/rules", "last_fired"),
            ("/api/v1/rules/r", "last_fired"),
            ("/api/v1/schedules", "last_run"),
            ("/api/v1/schedules/upcoming", "last_run"),
        ] {
            let (status, body) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token} {uri}: {body}");
            let shown = match body.as_array() {
                Some(all) => all.iter().find(|s| s["id"] == "r").unwrap(),
                None => &body,
            };
            assert_eq!(shown["id"], "r", "{token} {uri}: {shown}");
            assert_eq!(!shown[field].is_null(), told, "{token} {uri}: {shown}");
        }
        let (status, body) = home
            .send(Method::GET, "/api/v1/schedules/r/runs", token, None)
            .await;
        let wanted = match told {
            true => StatusCode::OK,
            false => StatusCode::FORBIDDEN,
        };
        assert_eq!(status, wanted, "{token}: {body}");
    }
}

/// The household's own briefs, routines and rules hold what it wrote, a member's name or a webhook's
/// key; a visitor sees that there is one, when, and whether it is paused.
#[tokio::test]
async fn a_visitor_reads_no_words_of_a_schedule_they_did_not_make() {
    let (home, scheduler, _dir) = home().await;
    let says = |id: &str, maker: Option<&String>, kind: Value| CreateScheduleRequest {
        id: id.into(),
        label: format!("The {id}"),
        cron: "0 0 7 * * *".into(),
        fire_at: None,
        once: false,
        timezone: "UTC".into(),
        kind: serde_json::from_value(kind).unwrap(),
        ask_if_missed: false,
        made_by: maker.cloned(),
        by_unknown: false,
    };
    let actions = json!([
        {"type": "notify", "title": "house secret", "body": "house secret"},
        {"type": "device_power", "device_id": "lamp", "on": true},
    ]);
    let source = json!({"kind": "sensor", "device_id": "door", "signal": "contact"});
    for (id, maker, kind) in [
        (
            "brief",
            Some(&home.liz),
            json!({"type": "agent_prompt", "prompt": "house secret"}),
        ),
        (
            "hook",
            None,
            json!({"type": "webhook", "webhook_url": "https://hook.test/house secret"}),
        ),
        (
            "routine",
            Some(&home.jerry),
            json!({"type": "routine", "actions": actions}),
        ),
        (
            "rule",
            Some(&home.liz),
            json!({"type": "sensor_trigger", "source": source, "actions": actions}),
        ),
        // Made while she was a member.
        (
            "adas",
            Some(&home.ada),
            json!({"type": "agent_prompt", "prompt": "her own words"}),
        ),
    ] {
        scheduler.create_task(says(id, maker, kind)).await.unwrap();
    }
    scheduler.pause_task("hook").await.unwrap();

    let lists = [
        "/api/v1/schedules",
        "/api/v1/schedules/upcoming",
        "/api/v1/rules",
        "/api/v1/rules/rule",
    ];
    for uri in lists {
        for token in [JERRY, LIZ] {
            let (status, body) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token} {uri}: {body}");
            assert!(
                body.to_string().contains("house secret"),
                "{token} {uri}: {body}"
            );
        }
        for token in [ADA, TABLET] {
            let (status, body) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token} {uri}: {body}");
            let text = body.to_string();
            assert!(!text.contains("house secret"), "{token} {uri}: {text}");
            for member in [&home.jerry, &home.liz] {
                assert!(!text.contains(member.as_str()), "{token} {uri}: {text}");
            }
        }
    }

    for (token, own) in [(ADA, "her own words"), (TABLET, "")] {
        let (_, listed) = home
            .send(Method::GET, "/api/v1/schedules", token, None)
            .await;
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 5, "{token}: every one is still listed");
        let of = |id: &str| listed.iter().find(|s| s["id"] == id).unwrap();
        assert_eq!(of("brief")["label"], "The brief");
        assert_eq!(of("brief")["cron"], "0 0 7 * * *");
        assert_eq!(of("hook")["paused"], true);
        assert_eq!(of("adas")["kind"]["prompt"], own, "{token}");
    }

    // In a home of one, a phone linked to nobody is that person's.
    for member in [&home.liz, &home.ada] {
        let uri = format!("/api/v1/profiles/{member}");
        let (status, body) = home.send(Method::DELETE, &uri, JERRY, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (_, listed) = home
        .send(Method::GET, "/api/v1/schedules", TABLET, None)
        .await;
    assert!(listed.to_string().contains("house secret"), "{listed}");
}

#[tokio::test]
async fn a_member_sets_a_private_reminder_only_for_themselves() {
    let (home, scheduler, _dir) = home().await;
    let private = |id: &str, member: &str, prompt: &str| {
        json!({
            "id": id, "name": "Tablets", "cron": "0 0 20 * * *",
            "kind": {"type": "member_reminder", "profile_id": member, "prompt": prompt},
        })
    };
    let uri = "/api/v1/schedules";

    // For someone else, or about nothing: refused, and nothing is stored.
    for body in [
        private("x", &home.jerry, "Take the tablets"),
        private("x", "", " "),
    ] {
        let (status, answer) = home.send(Method::POST, uri, LIZ, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["code"], "private_reminder", "{answer}");
    }
    assert!(scheduler.list_tasks().await.unwrap().is_empty());

    let body = private("mine", "", "Take the tablets");
    let (status, made) = home.send(Method::POST, uri, LIZ, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(
        stored(&scheduler, "mine").await.kind.member(),
        Some(home.liz.as_str())
    );

    // Its member reads it; nobody else, the owner included.
    let (_, listed) = home.send(Method::GET, uri, LIZ, None).await;
    assert_eq!(listed[0]["kind"]["prompt"], "Take the tablets", "{listed}");
    assert_eq!(listed[0]["label"], "Tablets", "{listed}");
    for token in [JERRY, ADA, TABLET] {
        let (status, listed) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed.as_array().unwrap().len(), 1, "its time still shows");
        assert!(!listed.to_string().contains("ablets"), "{token}: {listed}");
    }
    let (status, _) = home
        .send(Method::DELETE, "/api/v1/schedules/mine", JERRY, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A client sends every action back with an edit, blanks and all, once its member is no guest.
#[tokio::test]
async fn a_routine_read_by_a_visitor_is_not_saved_back_blank() {
    let (home, scheduler, _dir) = home().await;
    let routine = json!({
        "id": "s", "name": "Evening", "cron": "0 0 19 * * *",
        "kind": {"type": "routine", "actions": [
            {"type": "device_power", "device_id": "porch", "on": true},
            {"type": "notify", "title": "Gate", "body": "Lock it"},
        ]},
    });
    let uri = "/api/v1/schedules";
    let (status, made) = home.send(Method::POST, uri, LIZ, Some(routine)).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (_, listed) = home.send(Method::GET, uri, ADA, None).await;
    let shown = &listed[0]["kind"];
    assert_eq!(shown["actions"][1]["title"], "", "{listed}");

    let edit = json!({"kind": shown});
    let (status, answer) = home
        .send(Method::PUT, "/api/v1/schedules/s", LIZ, Some(edit))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains("title"));
    assert_eq!(json!(stored(&scheduler, "s").await.kind), made["kind"]);
}

#[tokio::test]
async fn a_caller_the_pond_cannot_place_is_told_to_ask_again_for_the_schedules() {
    let (home, _scheduler, _dir) = home().await;
    for (kind, body) in [("schedules", brief("s")), ("rules", rule("r"))] {
        let uri = format!("/api/v1/{kind}");
        let (status, made) = home.send(Method::POST, &uri, LIZ, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
    }
    sqlx::query("ALTER TABLE profiles RENAME TO unreadable")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    for uri in [
        "/api/v1/schedules",
        "/api/v1/schedules/upcoming",
        "/api/v1/rules",
        "/api/v1/rules/r",
    ] {
        let (status, body) = home.send(Method::GET, uri, LIZ, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {body}");
        let told = body["error"].as_str().unwrap();
        assert!(told.contains("try again"), "{uri}: {body}");
    }
}

#[tokio::test]
async fn deleting_a_member_takes_their_private_reminders_and_leaves_the_rest() {
    let (home, scheduler, _dir) = home().await;
    let reminder = json!({
        "id": "mine", "name": "Tablets", "cron": "0 0 20 * * *",
        "kind": {"type": "member_reminder", "profile_id": "", "prompt": "Take the tablets"},
    });
    for body in [reminder, brief("s")] {
        let made = home
            .send(Method::POST, "/api/v1/schedules", LIZ, Some(body))
            .await;
        assert_eq!(made.0, StatusCode::CREATED);
    }
    let uri = format!("/api/v1/profiles/{}", home.liz);
    let (status, answer) = home.send(Method::DELETE, &uri, JERRY, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // A reminder only its member could change would otherwise run for nobody, for good.
    let left = scheduler.list_tasks().await.unwrap();
    let ids: Vec<&str> = left.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["s"]);
    // The household's one outlives its maker, for the owner to change.
    let (status, answer) = home
        .send(Method::DELETE, "/api/v1/schedules/s", JERRY, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

/// A timer says who set it only so its run goes by what they may do.
#[tokio::test]
async fn a_timer_is_any_members_to_stop_and_names_nobody() {
    let (home, scheduler, _dir) = home().await;
    scheduler
        .create_task(CreateScheduleRequest {
            id: "timer-1".into(),
            label: "Eggs".into(),
            cron: "@once".into(),
            fire_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            once: false,
            timezone: "UTC".into(),
            kind: TaskKind::AgentPrompt {
                prompt: "The eggs are done".into(),
            },
            ask_if_missed: false,
            made_by: Some(home.jerry.clone()),
            by_unknown: false,
        })
        .await
        .unwrap();
    for uri in ["/api/v1/schedules", "/api/v1/schedules/upcoming"] {
        let (status, listed) = home.send(Method::GET, uri, LIZ, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert!(listed.to_string().contains("Eggs"), "{uri}: {listed}");
        assert!(!listed.to_string().contains(&home.jerry), "{uri}: {listed}");
    }
    let uri = "/api/v1/schedules/timer-1";
    for (token, wanted) in [(ADA, StatusCode::FORBIDDEN), (LIZ, StatusCode::OK)] {
        let (status, answer) = home.send(Method::DELETE, uri, token, None).await;
        assert_eq!(status, wanted, "{token}: {answer}");
    }
}

/// Ada made these while she was a member, or asked for them in chat.
#[tokio::test]
async fn a_guest_changes_no_household_schedule_not_even_one_they_made() {
    let (home, scheduler, _dir) = home().await;
    let made = |id: &str, kind| CreateScheduleRequest {
        id: id.into(),
        label: "Ada's".into(),
        cron: "0 0 7 * * *".into(),
        timezone: "UTC".into(),
        kind,
        fire_at: None,
        once: false,
        ask_if_missed: false,
        made_by: Some(home.ada.clone()),
        by_unknown: false,
    };
    let household = TaskKind::AgentPrompt {
        prompt: "Read the news".into(),
    };
    let private = TaskKind::MemberReminder {
        profile_id: home.ada.clone(),
        prompt: "Call home".into(),
    };
    scheduler.create_task(made("s", household)).await.unwrap();
    scheduler.create_task(made("p", private)).await.unwrap();

    for (method, uri, edit) in changes("schedules", "s") {
        let (status, answer) = home.send(method.clone(), &uri, ADA, edit).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {answer}");
    }
    // Her own private one stays hers to change, but not to hand to the household to run.
    let own = "/api/v1/schedules/p";
    let hook = json!({"kind": {"type": "webhook", "webhook_url": "https://example.com"}});
    let (status, answer) = home.send(Method::PUT, own, ADA, Some(hook)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let edit = json!({"prompt": "Call home tonight"});
    let (status, answer) = home.send(Method::PUT, own, ADA, Some(edit)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        home.send(Method::DELETE, own, ADA, None).await.0,
        StatusCode::OK
    );
}
