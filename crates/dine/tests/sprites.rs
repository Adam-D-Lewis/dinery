//! Fly.io Sprites as a place for a sandbox (docs/design/sprites.md): only
//! when switched on, on the control plane, with the fleet's Fly token.

use crate::common;
use common::fake::World;
use dine_proto::{AgentSpec, Harness, Place, ProjectSource, Request, Response, StartTune};

fn new_on_a_sprite() -> Request {
    Request::New {
        bare: None,
        projects: vec![ProjectSource::Empty {
            name: "work".into(),
        }],
        agent: AgentSpec {
            harness: Harness::Command {
                line: "true".into(),
            },
            prompt: None,
        },
        credentials: Some(vec![]),
        files: vec![],
        network: None,
        delegate: 0,
        browser_profiles: vec![],
        tune: StartTune {
            place: Place::Sprite,
            ..Default::default()
        },
    }
}

fn refused(r: Response, words: &str) {
    match r {
        Response::Error { message } => assert!(message.contains(words), "{message}"),
        other => panic!("expected a refusal with {words:?}, got {other:?}"),
    }
}

#[tokio::test]
async fn an_agent_goes_to_a_sprite_only_when_sprites_are_switched_on() {
    let w = World::start();
    refused(w.d.request(new_on_a_sprite()).await, "DINE_SPRITES");
    assert!(
        matches!(w.d.request(Request::List).await, Response::Workspaces { workspaces, .. } if workspaces.is_empty())
    );
}

#[tokio::test]
async fn a_sprite_needs_the_fleets_fly_token() {
    let w = World::start_with(vec![("DINE_SPRITES".into(), "1".into())]);
    refused(w.d.request(new_on_a_sprite()).await, "dine cred add fly");
}
